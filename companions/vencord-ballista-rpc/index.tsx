/*
 * BallistaRPC — Official Vencord / Equicord Companion Plugin for Ballista
 *
 * Bridges third-party Discord clients (Vesktop, Equibop, Vencord, Equicord, Legcord)
 * to Ballista's native Rust Discord plugin over a local loopback WebSocket (127.0.0.1).
 *
 * Supports all 12 Ballista Discord actions with real-time 2-way state and zero OAuth2 setup:
 *   - Microphone Mute & Input Volume dial
 *   - Deafen & Output Volume dial
 *   - Push to Talk & Input Mode toggle
 *   - Discord Camera (instant 1-click video on/off toggle)
 *   - Screen Share (opens client/Wayland picker to start; 1-click stop when live)
 *   - Call Mixer (live participants, speaking rings, per-user volume & local mute)
 *   - Voice Channel switcher (key + dial carousel)
 *   - Text Channel quick switcher
 *   - Server Status (live unreads & online presence)
 *   - Notification Hub (live DMs & mentions)
 *   - Soundboard clips
 */

import { definePluginSettings } from "@api/Settings";
import definePlugin, { OptionType } from "@utils/types";
import { findByPropsLazy, findStoreLazy } from "@webpack";
import {
    ChannelStore,
    FluxDispatcher,
    GuildMemberStore,
    GuildStore,
    NavigationRouter,
    RestAPI,
    SelectedChannelStore,
    UserStore,
    VoiceStateStore,
} from "@webpack/common";

const MediaEngineStore = findStoreLazy("MediaEngineStore");
const ApplicationStreamingStore = findStoreLazy("ApplicationStreamingStore");
const GuildChannelStore = findStoreLazy("GuildChannelStore");
const GuildMemberCountStore = findStoreLazy("GuildMemberCountStore");
const PresenceStore = findStoreLazy("PresenceStore");
const SpeakingStore = findStoreLazy("SpeakingStore");
const ReadStateStore = findStoreLazy("ReadStateStore");
const GuildReadStateStore = findStoreLazy("GuildReadStateStore");
const UserGuildSettingsStore = findStoreLazy("UserGuildSettingsStore");
const SoundboardStore = findStoreLazy("SoundboardStore");

const ToggleSelfMuteMod = findByPropsLazy("toggleSelfMute");
const ToggleSelfDeafMod = findByPropsLazy("toggleSelfDeaf");
const SetVideoMod = findByPropsLazy("setVideoEnabled");
const StopStreamMod = findByPropsLazy("stopStream");
const StreamKeyMod = findByPropsLazy("encodeStreamKey");
const OpenGoLiveMod = findByPropsLazy("openGoLiveModal");
const SetModeMod = findByPropsLazy("setMode");
const SetInputVolMod = findByPropsLazy("setInputVolume");
const SetOutputVolMod = findByPropsLazy("setOutputVolume");
const SetLocalVolMod = findByPropsLazy("setLocalVolume");
const ToggleLocalMuteMod = findByPropsLazy("toggleLocalMute");
const VoiceChannelMod = findByPropsLazy("selectVoiceChannel");
const TextChannelMod = findByPropsLazy("selectChannel");
const SoundboardActions = findByPropsLazy("maybeFetchSoundboardSounds");

const settings = definePluginSettings({
    port: {
        type: OptionType.NUMBER,
        description: "Localhost WebSocket port matching Ballista Discord settings (default 6469)",
        default: 6469,
        restartNeeded: false,
    },
    token: {
        type: OptionType.STRING,
        description: "Optional shared auth token matching Ballista Discord settings",
        default: "",
        restartNeeded: false,
    },
});

let ws: WebSocket | null = null;
let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
let stopped = false;

const trackedGuildIds = new Set<string>();
const guildRestOnlineCache = new Map<string, { online: number; fetchedAt: number }>();
const guildRestInFlight = new Set<string>();
const GUILD_REST_TTL_MS = 60000;
let guildRestRateLimitedUntil = 0;
let lastPresenceRefreshAt = 0;

function send(payload: Record<string, unknown>) {
    if (ws && ws.readyState === WebSocket.OPEN) {
        try {
            ws.send(JSON.stringify(payload));
        } catch {
            // Reconnect loop handles broken sockets
        }
    }
}

function buildUser(u: any) {
    if (!u) return { id: "", username: "", global_name: "", avatar: null };
    return {
        id: String(u.id ?? ""),
        username: String(u.username ?? ""),
        global_name: String(u.globalName ?? u.global_name ?? ""),
        avatar: u.avatar ? String(u.avatar) : null,
    };
}

function getMyVoiceState(): any {
    const meId = String(UserStore?.getCurrentUser?.()?.id ?? "");
    const vcId = SelectedChannelStore?.getVoiceChannelId?.() ?? null;
    if (!meId || !vcId) return null;
    if (typeof (VoiceStateStore as any)?.getVoiceStateForUser === "function") {
        const direct = (VoiceStateStore as any).getVoiceStateForUser(meId);
        if (direct) return direct;
    }
    const states = VoiceStateStore?.getVoiceStatesForChannel?.(vcId) ?? {};
    const list = Array.isArray(states) ? states : Object.values(states);
    for (const vs of list as any[]) {
        if (String(vs?.userId ?? vs?.user_id ?? "") === meId) return vs;
    }
    return null;
}

function buildMediaStreamState() {
    const vcId = SelectedChannelStore?.getVoiceChannelId?.() ?? null;
    if (!vcId) return { video_enabled: false, screen_sharing: false };
    const myVs = getMyVoiceState();
    return {
        video_enabled: Boolean(MediaEngineStore?.isVideoEnabled?.() || myVs?.selfVideo),
        screen_sharing: Boolean(ApplicationStreamingStore?.getCurrentUserActiveStream?.() || myVs?.selfStream),
    };
}

function encodeActiveStreamKey(stream: any): string | null {
    if (!stream) return null;
    if (typeof StreamKeyMod?.encodeStreamKey === "function") {
        const k = StreamKeyMod.encodeStreamKey(stream);
        if (k) return String(k);
    }
    const cid = stream.channelId ?? stream.channel_id;
    const oid = stream.ownerId ?? stream.owner_id ?? UserStore?.getCurrentUser?.()?.id;
    const gid = stream.guildId ?? stream.guild_id;
    if (!cid || !oid) return null;
    return gid ? `guild:${gid}:${cid}:${oid}` : `call:${cid}:${oid}`;
}

function clickVoicePanelButton(labelNeedles: string[], fallbackIndex: number | null): boolean {
    const buttons = Array.from(document.querySelectorAll("button[aria-label]")) as HTMLButtonElement[];
    for (const btn of buttons) {
        const lbl = String(btn.getAttribute("aria-label") || "").toLowerCase();
        if (labelNeedles.some((needle) => lbl.includes(needle))) {
            btn.click();
            return true;
        }
    }
    if (fallbackIndex !== null) {
        const actionBars = Array.from(document.querySelectorAll('[class*="actionButtons_"]'));
        for (const bar of actionBars) {
            const btns = Array.from(bar.querySelectorAll("button")) as HTMLButtonElement[];
            if (btns.length >= 2 && btns[fallbackIndex]) {
                btns[fallbackIndex].click();
                return true;
            }
        }
    }
    return false;
}

function buildVoiceSettings() {
    const mute = Boolean(MediaEngineStore?.isSelfMute?.());
    const deaf = Boolean(MediaEngineStore?.isSelfDeaf?.());
    let rawMode = "VOICE_ACTIVITY";
    try {
        const m = MediaEngineStore?.getMode?.();
        if (typeof m === "string") rawMode = m;
        else if (m && typeof m.type === "string") rawMode = m.type;
    } catch { /* ignore */ }
    const input_mode = rawMode.toUpperCase().includes("PUSH") ? "PUSH_TO_TALK" : "VOICE_ACTIVITY";
    const iv = Number(MediaEngineStore?.getInputVolume?.());
    const ov = Number(MediaEngineStore?.getOutputVolume?.());
    const media = buildMediaStreamState();
    return {
        mute,
        deaf,
        video_enabled: media.video_enabled,
        screen_sharing: media.screen_sharing,
        input_mode,
        input_volume: Number.isFinite(iv) ? Math.max(0, Math.min(100, iv)) : 100,
        output_volume: Number.isFinite(ov) ? Math.max(0, Math.min(200, ov)) : 100,
    };
}

function buildGuilds() {
    const out: Array<{ id: string; name: string; icon_url: string | null }> = [];
    const raw = GuildStore?.getGuilds?.();
    if (raw) {
        const list = Array.isArray(raw) ? raw : Object.values(raw);
        for (const g of list as any[]) {
            if (!g?.id) continue;
            const id = String(g.id);
            out.push({
                id,
                name: String(g.name || "Server"),
                icon_url: g.icon ? `https://cdn.discordapp.com/icons/${id}/${g.icon}.png?size=128` : null,
            });
        }
    }
    out.sort((a, b) => a.name.toLowerCase().localeCompare(b.name.toLowerCase()));
    return out;
}

function buildChannelsForGuild(guildId: string) {
    const out: Array<{ id: string; name: string; kind: number }> = [];
    const seen = new Set<string>();
    const gch = GuildChannelStore?.getChannels?.(guildId);
    if (gch) {
        for (const bucket of [gch.SELECTABLE, gch.VOCAL]) {
            if (!Array.isArray(bucket)) continue;
            for (const item of bucket) {
                const ch = item?.channel ?? item;
                if (!ch?.id || seen.has(String(ch.id))) continue;
                seen.add(String(ch.id));
                out.push({
                    id: String(ch.id),
                    name: String(ch.name || "channel"),
                    kind: Number(ch.type ?? 0),
                });
            }
        }
    }
    out.sort((a, b) => a.name.toLowerCase().localeCompare(b.name.toLowerCase()));
    return out;
}

function buildSoundsForGuild(guildId: string) {
    const out: Array<Record<string, unknown>> = [];
    const raw = SoundboardStore?.getSoundsForGuild?.(guildId)
        ?? SoundboardStore?.getSounds?.()?.get?.(guildId)
        ?? [];
    const iter = Array.isArray(raw) ? raw : Array.from(raw as Iterable<any>);
    for (const s of iter) {
        const sid = String(s?.soundId ?? s?.sound_id ?? s?.id ?? "");
        if (!sid) continue;
        out.push({
            sound_id: sid,
            name: String(s.name || "Sound"),
            source_guild_id: s.guildId ? String(s.guildId) : guildId || null,
            emoji_id: s.emojiId ? String(s.emojiId) : null,
            emoji_name: s.emojiName ? String(s.emojiName) : null,
        });
    }
    out.sort((a, b) => String(a.name).toLowerCase().localeCompare(String(b.name).toLowerCase()));
    return out;
}

function buildActiveVoice() {
    const channelId = SelectedChannelStore?.getVoiceChannelId?.() ?? null;
    if (!channelId) {
        return { channel_id: null, guild_id: null, channel_name: "", participants: [], speaking_users: [] };
    }
    const ch = ChannelStore?.getChannel?.(channelId);
    const guildId = ch?.guild_id ? String(ch.guild_id) : null;
    const channelName = String(ch?.name || "Voice");
    const meId = String(UserStore?.getCurrentUser?.()?.id ?? "");
    const participants: Array<Record<string, unknown>> = [];
    const speaking_users: string[] = [];

    const states = VoiceStateStore?.getVoiceStatesForChannel?.(channelId) ?? {};
    const list = Array.isArray(states) ? states : Object.values(states);
    for (const vs of list as any[]) {
        const uid = String(vs?.userId ?? vs?.user_id ?? "");
        if (!uid) continue;
        if (SpeakingStore?.isSpeaking?.(uid)) speaking_users.push(uid);
        if (uid === meId) continue;
        const u = UserStore?.getUser?.(uid);
        const nick = guildId ? (GuildMemberStore?.getNick?.(guildId, uid) ?? "") : "";
        const username = String(u?.username || uid);
        const displayName = String(nick || u?.globalName || username);
        const rawVol = Number(MediaEngineStore?.getLocalVolume?.(uid));
        participants.push({
            user_id: uid,
            username,
            display_name: displayName,
            avatar_hash: u?.avatar ? String(u.avatar) : null,
            volume: Number.isFinite(rawVol) ? Math.round(Math.max(0, Math.min(200, rawVol))) : 100,
            mute: Boolean(MediaEngineStore?.isLocalMute?.(uid)),
            is_bot: Boolean(u?.bot),
            suppressed: Boolean(vs?.suppress || vs?.selfMute || vs?.mute),
        });
    }
    participants.sort((a, b) =>
        String(a.display_name).toLowerCase().localeCompare(String(b.display_name).toLowerCase())
    );
    return { channel_id: String(channelId), guild_id: guildId, channel_name: channelName, participants, speaking_users };
}

function buildGuildStats(guildId: string) {
    let unreads = 0;
    let unread_channels = 0;
    let online = 0;
    let online_known = false;
    const guildMuted = Boolean(UserGuildSettingsStore?.isMuted?.(guildId));
    const chs = buildChannelsForGuild(guildId);

    if (typeof GuildReadStateStore?.getMentionCount === "function") {
        const gm = Number(GuildReadStateStore.getMentionCount(guildId) ?? 0);
        if (Number.isFinite(gm) && gm > 0) unreads = gm;
    }
    let chMentions = 0;
    for (const ch of chs) {
        const m = Number(ReadStateStore?.getMentionCount?.(ch.id) ?? 0);
        if (Number.isFinite(m) && m > 0) {
            chMentions += m;
        } else if (
            !guildMuted &&
            !UserGuildSettingsStore?.isChannelMuted?.(guildId, ch.id) &&
            ReadStateStore?.hasUnread?.(ch.id)
        ) {
            unread_channels += 1;
        }
    }
    if (chMentions > unreads) unreads = chMentions;

    if (typeof GuildMemberCountStore?.getOnlineCount === "function") {
        const mc = Number(GuildMemberCountStore.getOnlineCount(guildId));
        if (Number.isFinite(mc) && mc > 0) {
            online = mc;
            online_known = true;
        }
    }
    const cachedRest = guildRestOnlineCache.get(guildId);
    if (cachedRest && Number.isFinite(cachedRest.online)) {
        if (!online_known || (online === 0 && cachedRest.online > 0)) {
            online = cachedRest.online;
            online_known = true;
        }
    }
    if (
        online === 0 &&
        typeof (GuildMemberStore as any)?.getMemberIds === "function" &&
        typeof PresenceStore?.getStatus === "function"
    ) {
        const mids = (GuildMemberStore as any).getMemberIds(guildId);
        if (Array.isArray(mids) && mids.length > 0 && mids.length <= 2000) {
            let active = 0;
            for (const uid of mids) {
                const st = String(PresenceStore.getStatus(uid) || "offline").toLowerCase();
                if (st !== "offline" && st !== "invisible") active += 1;
            }
            if (active > 0) {
                online = active;
                online_known = true;
            }
        }
    }
    if (online === 0) {
        const g: any = GuildStore?.getGuild?.(guildId);
        const pm = Number(g?.presenceCount ?? g?.approximatePresenceCount ?? 0);
        if (Number.isFinite(pm) && pm > 0) {
            online = pm;
            online_known = true;
        }
    }
    if (online === 0 && VoiceStateStore?.getVoiceStatesForChannel) {
        let vcUsers = 0;
        for (const ch of chs) {
            if (ch.kind !== 2 && ch.kind !== 13) continue;
            const states = VoiceStateStore.getVoiceStatesForChannel(ch.id) ?? {};
            vcUsers += Array.isArray(states) ? states.length : Object.keys(states).length;
        }
        if (vcUsers > 0) {
            online = vcUsers;
            online_known = true;
        }
    }
    return { unreads, unread_channels, online, online_known };
}

function emitGuildStats(guildId: string) {
    if (!guildId) return;
    const st = buildGuildStats(guildId);
    send({
        type: "server_stats",
        guild_id: guildId,
        unreads: st.unreads,
        unread_channels: st.unread_channels,
        online: st.online,
        online_known: st.online_known,
    });
}

function maybeFetchGuildOnlineViaRest(guildId: string, force: boolean) {
    if (!guildId || typeof RestAPI?.get !== "function") return;
    const now = Date.now();
    if (now < guildRestRateLimitedUntil) return;
    if (guildRestInFlight.has(guildId)) return;
    const cached = guildRestOnlineCache.get(guildId);
    if (!force && cached && now - cached.fetchedAt < GUILD_REST_TTL_MS) return;

    if (!force && typeof GuildMemberCountStore?.getOnlineCount === "function") {
        const live = Number(GuildMemberCountStore.getOnlineCount(guildId));
        if (Number.isFinite(live) && live > 0) return;
    }

    guildRestInFlight.add(guildId);
    RestAPI.get({ url: `/guilds/${guildId}?with_counts=true` })
        .then((res: any) => {
            const body = res?.body ?? res ?? {};
            const approx = Number(body.approximate_presence_count ?? body.presence_count ?? NaN);
            if (Number.isFinite(approx) && approx >= 0) {
                guildRestOnlineCache.set(guildId, { online: approx, fetchedAt: Date.now() });
                emitGuildStats(guildId);
            }
        })
        .catch((err: any) => {
            const status = Number(err?.status ?? err?.body?.code ?? 0);
            if (status === 429) {
                const retryMs = Math.max(15000, Number(err?.body?.retry_after ?? 30) * 1000);
                guildRestRateLimitedUntil = Date.now() + retryMs;
            }
        })
        .finally(() => {
            guildRestInFlight.delete(guildId);
        });
}

function isChannelMutedForNotifications(ch: any): boolean {
    if (!ch?.id) return false;
    const cid = String(ch.id);
    const gid = ch.guild_id ? String(ch.guild_id) : null;
    if (gid && UserGuildSettingsStore?.isMuted?.(gid)) return true;
    if (UserGuildSettingsStore?.isChannelMuted?.(gid, cid)) return true;
    return false;
}

function buildActiveUnreadNotificationChannels(): string[] | null {
    if (!ReadStateStore) return null;
    const active = new Set<string>();
    const states = typeof ReadStateStore.getAllReadStates === "function"
        ? ReadStateStore.getAllReadStates()
        : null;
    if (Array.isArray(states)) {
        for (const rs of states) {
            const cid = String(rs?.channelId ?? rs?.id ?? "");
            if (!cid) continue;
            const ch = ChannelStore?.getChannel?.(cid);
            if (isChannelMutedForNotifications(ch)) continue;
            const mentions = Number(ReadStateStore.getMentionCount?.(cid) ?? 0);
            const isDm = Boolean(ch && (ch.type === 1 || ch.type === 3));
            const dmUnread = isDm && Boolean(ReadStateStore.hasUnread?.(cid));
            if (mentions > 0 || dmUnread) active.add(cid);
        }
        return Array.from(active);
    }
    const dms = (ChannelStore as any)?.getMutablePrivateChannels?.() ?? {};
    for (const ch of Object.values(dms) as any[]) {
        if (!ch?.id) continue;
        const cid = String(ch.id);
        if (isChannelMutedForNotifications(ch)) continue;
        if (Number(ReadStateStore.getMentionCount?.(cid) ?? 0) > 0 || ReadStateStore.hasUnread?.(cid)) {
            active.add(cid);
        }
    }
    for (const g of buildGuilds()) {
        if (UserGuildSettingsStore?.isMuted?.(g.id)) continue;
        for (const ch of buildChannelsForGuild(g.id)) {
            if (UserGuildSettingsStore?.isChannelMuted?.(g.id, ch.id)) continue;
            if (Number(ReadStateStore.getMentionCount?.(ch.id) ?? 0) > 0) active.add(ch.id);
        }
    }
    return Array.from(active);
}

function emitUnreadSync() {
    const unreadIds = buildActiveUnreadNotificationChannels();
    if (Array.isArray(unreadIds)) {
        send({ type: "notifications_sync", unread_channel_ids: unreadIds });
    }
}

function emitSnapshot() {
    const guilds = buildGuilds();
    const active_voice = buildActiveVoice();
    const server_unreads: Record<string, number> = {};
    const server_unread_channels: Record<string, number> = {};
    const server_online: Record<string, number> = {};
    for (const g of guilds) {
        const st = buildGuildStats(g.id);
        server_unreads[g.id] = st.unreads;
        server_unread_channels[g.id] = st.unread_channels;
        if (st.online_known || st.online > 0) server_online[g.id] = st.online;
    }
    send({
        type: "state_snapshot",
        token: settings.store.token?.trim() || "",
        client: "BallistaRPC (Vencord/Equicord)",
        user: buildUser(UserStore?.getCurrentUser?.()),
        voice: buildVoiceSettings(),
        guilds,
        active_voice,
        speaking_users: active_voice.speaking_users,
        server_unreads,
        server_unread_channels,
        server_online,
        unread_channel_ids: buildActiveUnreadNotificationChannels(),
    });
    for (const gid of trackedGuildIds) {
        maybeFetchGuildOnlineViaRest(gid, false);
    }
}

function handleCommand(cmd: any) {
    if (!cmd || typeof cmd !== "object") return;
    switch (cmd.type) {
        case "set_voice_mute": {
            const desired = Boolean(cmd.mute);
            const cur = Boolean(MediaEngineStore?.isSelfMute?.());
            if (cur !== desired) {
                if (typeof ToggleSelfMuteMod?.toggleSelfMute === "function") {
                    ToggleSelfMuteMod.toggleSelfMute();
                } else {
                    FluxDispatcher.dispatch({ type: "AUDIO_TOGGLE_SELF_MUTE", context: "default", playSoundEffect: true });
                }
            }
            setTimeout(() => send({ type: "voice_settings", ...buildVoiceSettings() }), 60);
            break;
        }
        case "set_voice_deaf": {
            const desired = Boolean(cmd.deaf);
            const cur = Boolean(MediaEngineStore?.isSelfDeaf?.());
            if (cur !== desired) {
                if (typeof ToggleSelfDeafMod?.toggleSelfDeaf === "function") {
                    ToggleSelfDeafMod.toggleSelfDeaf();
                } else {
                    FluxDispatcher.dispatch({ type: "AUDIO_TOGGLE_SELF_DEAF", context: "default", playSoundEffect: true });
                }
            }
            setTimeout(() => send({ type: "voice_settings", ...buildVoiceSettings() }), 60);
            break;
        }
        case "set_voice_input_mode": {
            const mode = String(cmd.mode || "VOICE_ACTIVITY");
            const opts = MediaEngineStore?.getModeOptions?.() ?? {};
            if (typeof SetModeMod?.setMode === "function") {
                SetModeMod.setMode(mode, opts);
            } else {
                FluxDispatcher.dispatch({ type: "AUDIO_SET_MODE", context: "default", mode, options: opts });
            }
            setTimeout(() => send({ type: "voice_settings", ...buildVoiceSettings() }), 60);
            break;
        }
        case "set_input_volume": {
            const vol = Number(cmd.volume ?? 100);
            if (typeof SetInputVolMod?.setInputVolume === "function") {
                SetInputVolMod.setInputVolume(vol);
            } else {
                FluxDispatcher.dispatch({ type: "AUDIO_SET_INPUT_VOLUME", volume: vol });
            }
            setTimeout(() => send({ type: "voice_settings", ...buildVoiceSettings() }), 60);
            break;
        }
        case "set_output_volume": {
            const vol = Number(cmd.volume ?? 100);
            if (typeof SetOutputVolMod?.setOutputVolume === "function") {
                SetOutputVolMod.setOutputVolume(vol);
            } else {
                FluxDispatcher.dispatch({ type: "AUDIO_SET_OUTPUT_VOLUME", volume: vol });
            }
            setTimeout(() => send({ type: "voice_settings", ...buildVoiceSettings() }), 60);
            break;
        }
        case "select_voice_channel": {
            VoiceChannelMod?.selectVoiceChannel?.(cmd.channel_id ? String(cmd.channel_id) : null);
            setTimeout(() => send({ type: "voice_channel", ...buildActiveVoice() }), 120);
            break;
        }
        case "select_text_channel": {
            const cid = String(cmd.channel_id || "");
            if (!cid) break;
            const ch = ChannelStore?.getChannel?.(cid);
            const gid = ch?.guild_id ? String(ch.guild_id) : "@me";
            if (typeof NavigationRouter?.transitionTo === "function") {
                NavigationRouter.transitionTo(`/channels/${gid}/${cid}`);
            } else {
                TextChannelMod?.selectChannel?.({ guildId: gid === "@me" ? null : gid, channelId: cid });
            }
            break;
        }
        case "select_guild": {
            const gid = String(cmd.guild_id || "");
            if (!gid) break;
            if (typeof NavigationRouter?.transitionTo === "function") {
                NavigationRouter.transitionTo(`/channels/${gid}`);
            } else {
                const chs = buildChannelsForGuild(gid);
                const firstText = chs.find((c) => c.kind === 0 || c.kind === 5);
                TextChannelMod?.selectChannel?.({ guildId: gid, channelId: firstText?.id ?? null });
            }
            break;
        }
        case "set_user_voice_settings": {
            const uid = String(cmd.user_id || "");
            if (!uid) break;
            if (cmd.volume !== undefined && cmd.volume !== null) {
                const v = Number(cmd.volume);
                if (typeof SetLocalVolMod?.setLocalVolume === "function") {
                    SetLocalVolMod.setLocalVolume(uid, v, "default");
                } else {
                    FluxDispatcher.dispatch({ type: "AUDIO_SET_LOCAL_VOLUME", userId: uid, volume: v, context: "default" });
                }
            }
            if (cmd.mute !== undefined && cmd.mute !== null) {
                const cur = Boolean(MediaEngineStore?.isLocalMute?.(uid));
                if (cur !== Boolean(cmd.mute)) {
                    if (typeof ToggleLocalMuteMod?.toggleLocalMute === "function") {
                        ToggleLocalMuteMod.toggleLocalMute(uid, "default");
                    } else {
                        FluxDispatcher.dispatch({ type: "AUDIO_TOGGLE_LOCAL_MUTE", userId: uid, context: "default" });
                    }
                }
            }
            setTimeout(() => send({ type: "voice_channel", ...buildActiveVoice() }), 60);
            break;
        }
        case "fetch_guild_channels": {
            const gid = String(cmd.guild_id || "");
            if (gid) send({ type: "channels", guild_id: gid, channels: buildChannelsForGuild(gid) });
            break;
        }
        case "fetch_guild_sounds": {
            const gid = String(cmd.guild_id || "");
            if (gid) {
                SoundboardActions?.maybeFetchSoundboardSounds?.();
                send({ type: "sounds", guild_id: gid, sounds: buildSoundsForGuild(gid) });
            }
            break;
        }
        case "fetch_guild_stats": {
            const gid = String(cmd.guild_id || "");
            if (gid) {
                trackedGuildIds.add(gid);
                emitGuildStats(gid);
                maybeFetchGuildOnlineViaRest(gid, false);
            }
            break;
        }
        case "play_soundboard": {
            const slot = String(cmd.slot || "");
            const soundId = String(cmd.sound_id || "");
            const guildId = String(cmd.guild_id || "");
            const vcId = SelectedChannelStore?.getVoiceChannelId?.() ?? null;
            if (!vcId) {
                send({ type: "soundboard_result", slot, ok: false, label: "Join Voice First" });
                break;
            }
            const body: Record<string, string> = { sound_id: soundId };
            if (guildId) body.source_guild_id = guildId;
            RestAPI.post({ url: `/channels/${vcId}/send-soundboard-sound`, body })
                .then(() => send({ type: "soundboard_result", slot, ok: true, label: null }))
                .catch((err: any) =>
                    send({
                        type: "soundboard_result",
                        slot,
                        ok: false,
                        label: String(err?.body?.message || "Failed").slice(0, 22),
                    })
                );
            break;
        }
        case "set_video_enabled": {
            const slot = String(cmd.slot || "");
            const desired = Boolean(cmd.enabled);
            const vcId = SelectedChannelStore?.getVoiceChannelId?.() ?? null;
            if (!vcId) {
                send({ type: "action_feedback", slot, label: "Join Voice First" });
                break;
            }
            if (typeof SetVideoMod?.setVideoEnabled === "function") {
                SetVideoMod.setVideoEnabled(desired);
            } else {
                FluxDispatcher.dispatch({ type: "MEDIA_ENGINE_SET_VIDEO_ENABLED", enabled: desired });
            }
            setTimeout(() => send({ type: "voice_settings", ...buildVoiceSettings() }), 120);
            setTimeout(() => send({ type: "voice_settings", ...buildVoiceSettings() }), 450);
            break;
        }
        case "toggle_screen_share": {
            const slot = String(cmd.slot || "");
            const vcId = SelectedChannelStore?.getVoiceChannelId?.() ?? null;
            if (!vcId) {
                send({ type: "action_feedback", slot, label: "Join Voice First" });
                break;
            }
            const activeStream = ApplicationStreamingStore?.getCurrentUserActiveStream?.() ?? null;
            const isStreaming = Boolean(activeStream) || buildMediaStreamState().screen_sharing;
            if (isStreaming) {
                const streamKey = encodeActiveStreamKey(activeStream);
                if (streamKey && typeof StopStreamMod?.stopStream === "function") {
                    StopStreamMod.stopStream(streamKey);
                } else if (!clickVoicePanelButton(["stop streaming", "stop sharing"], null) && streamKey) {
                    FluxDispatcher.dispatch({ type: "STREAM_STOP", streamKey });
                }
                setTimeout(() => send({ type: "voice_settings", ...buildVoiceSettings() }), 120);
                setTimeout(() => send({ type: "voice_settings", ...buildVoiceSettings() }), 500);
            } else {
                if (!clickVoicePanelButton(["share your screen", "share screen"], 1)) {
                    if (typeof OpenGoLiveMod?.openGoLiveModal === "function") {
                        OpenGoLiveMod.openGoLiveModal({ analyticsLocation: "voice_panel" });
                    } else {
                        send({ type: "action_feedback", slot, label: "Picker Unavailable" });
                    }
                }
                setTimeout(() => send({ type: "voice_settings", ...buildVoiceSettings() }), 250);
                setTimeout(() => send({ type: "voice_settings", ...buildVoiceSettings() }), 1200);
                setTimeout(() => send({ type: "voice_settings", ...buildVoiceSettings() }), 3000);
            }
            break;
        }
        case "refresh_all":
        case "refresh_voice":
        case "refresh_guilds": {
            emitSnapshot();
            break;
        }
    }
}

const onVoiceChange = () => send({ type: "voice_settings", ...buildVoiceSettings() });
const onVoiceChannelChange = () => send({ type: "voice_channel", ...buildActiveVoice(), ...buildMediaStreamState() });
const onSpeaking = (ev: any) => {
    const uid = String(ev?.userId ?? "");
    if (!uid) return;
    send({ type: "speaking", user_id: uid, speaking: Boolean(ev?.speakingFlags && ev.speakingFlags !== 0) });
};
const onGuildListChange = () => send({ type: "guilds", guilds: buildGuilds() });
const onMessageCreate = (ev: any) => {
    if (ev?.optimistic) return;
    const msg = ev?.message;
    if (!msg?.author?.id) return;
    const meId = String(UserStore?.getCurrentUser?.()?.id ?? "");
    if (!meId || String(msg.author.id) === meId) return;
    const cid = String(msg.channel_id ?? "");
    if (!cid) return;
    const ch = ChannelStore?.getChannel?.(cid);
    const gid = ch?.guild_id ? String(ch.guild_id) : null;

    if (gid) {
        emitGuildStats(gid);
    }

    const curCid = String(SelectedChannelStore?.getChannelId?.() ?? "");
    if (curCid === cid && typeof document !== "undefined" && document.hasFocus?.()) return;
    if (isChannelMutedForNotifications(ch)) return;

    const isDm = Boolean(ch && (ch.type === 1 || ch.type === 3));
    const directMention = Array.isArray(msg.mentions) && msg.mentions.some((m: any) => String(m?.id) === meId);
    const everyoneMention = Boolean(
        msg.mention_everyone &&
        !(gid && UserGuildSettingsStore?.isSuppressEveryoneEnabled?.(gid))
    );
    let roleMention = false;
    if (
        gid &&
        Array.isArray(msg.mention_roles) &&
        msg.mention_roles.length > 0 &&
        !UserGuildSettingsStore?.isSuppressRolesEnabled?.(gid)
    ) {
        const member = GuildMemberStore?.getMember?.(gid, meId);
        const myRoles = Array.isArray(member?.roles) ? member.roles.map(String) : [];
        roleMention = msg.mention_roles.some((rid: any) => myRoles.includes(String(rid)));
    }

    if (isDm || directMention || everyoneMention || roleMention) {
        const av = msg.author.avatar
            ? `https://cdn.discordapp.com/avatars/${msg.author.id}/${msg.author.avatar}.png?size=128`
            : null;
        send({
            type: "notification",
            author_id: String(msg.author.id),
            channel_id: cid,
            guild_id: gid,
            username: String(msg.author.global_name || msg.author.globalName || msg.author.username || "User"),
            avatar_hash: msg.author.avatar ? String(msg.author.avatar) : null,
            icon_url: av,
        });
    }
};
const onChannelCleared = (ev: any) => {
    const cid = String(ev?.channelId ?? ev?.channel_id ?? ev?.channel?.id ?? "");
    if (cid) {
        send({ type: "notifications_clear_channel", channel_id: cid });
        const ch = ChannelStore?.getChannel?.(cid);
        if (ch?.guild_id) {
            emitGuildStats(String(ch.guild_id));
        }
    }
    setTimeout(emitUnreadSync, 180);
};
const onBulkReadOrDelete = () => {
    setTimeout(() => {
        emitUnreadSync();
        for (const g of buildGuilds()) {
            emitGuildStats(g.id);
        }
    }, 200);
};
const onConnectionHydrated = () => {
    setTimeout(emitSnapshot, 350);
};
const onGuildPresenceEvent = (ev: any) => {
    const gid = String(ev?.guildId ?? ev?.guild_id ?? "");
    if (gid) {
        if (trackedGuildIds.size === 0 || trackedGuildIds.has(gid)) {
            emitGuildStats(gid);
        }
        return;
    }
    if (trackedGuildIds.size > 0) {
        const now = Date.now();
        if (now - lastPresenceRefreshAt >= 10000) {
            lastPresenceRefreshAt = now;
            for (const tid of trackedGuildIds) {
                emitGuildStats(tid);
            }
        }
    }
};

const FLUX_SUBS: Array<[string, (ev: any) => void]> = [
    ["AUDIO_TOGGLE_SELF_MUTE", onVoiceChange],
    ["AUDIO_TOGGLE_SELF_DEAF", onVoiceChange],
    ["AUDIO_SET_MODE", onVoiceChange],
    ["AUDIO_SET_INPUT_VOLUME", onVoiceChange],
    ["AUDIO_SET_OUTPUT_VOLUME", onVoiceChange],
    ["MEDIA_ENGINE_SET_AUDIO_ENABLED", onVoiceChange],
    ["MEDIA_ENGINE_SET_VIDEO_ENABLED", onVoiceChange],
    ["STREAM_START", onVoiceChange],
    ["STREAM_STOP", onVoiceChange],
    ["STREAM_CREATE", onVoiceChange],
    ["STREAM_DELETE", onVoiceChange],
    ["STREAM_CLOSE", onVoiceChange],
    ["VOICE_STATE_UPDATES", onVoiceChannelChange],
    ["VOICE_CHANNEL_SELECT", onVoiceChannelChange],
    ["AUDIO_SET_LOCAL_VOLUME", onVoiceChannelChange],
    ["AUDIO_TOGGLE_LOCAL_MUTE", onVoiceChannelChange],
    ["SPEAKING", onSpeaking],
    ["MESSAGE_CREATE", onMessageCreate],
    ["CHANNEL_ACK", onChannelCleared],
    ["MESSAGE_ACK", onChannelCleared],
    ["CHANNEL_SELECT", onChannelCleared],
    ["CHANNEL_DELETE", onChannelCleared],
    ["BULK_ACK", onBulkReadOrDelete],
    ["MESSAGE_DELETE", onBulkReadOrDelete],
    ["MESSAGE_DELETE_BULK", onBulkReadOrDelete],
    ["USER_GUILD_SETTINGS_UPDATE", onBulkReadOrDelete],
    ["WINDOW_FOCUS", onBulkReadOrDelete],
    ["GUILD_CREATE", onGuildListChange],
    ["GUILD_DELETE", onGuildListChange],
    ["CONNECTION_OPEN", onConnectionHydrated],
    ["POST_CONNECTION_OPEN", onConnectionHydrated],
    ["CACHE_LOADED", onConnectionHydrated],
    ["CACHE_LOADED_LAZY", onConnectionHydrated],
    ["ONLINE_GUILD_MEMBER_COUNT_UPDATE", onGuildPresenceEvent],
    ["GUILD_MEMBER_LIST_UPDATE", onGuildPresenceEvent],
    ["PRESENCE_UPDATES", onGuildPresenceEvent],
];

function scheduleReconnect() {
    if (stopped) return;
    if (reconnectTimer) clearTimeout(reconnectTimer);
    reconnectTimer = setTimeout(connectWs, 2500);
}

function connectWs() {
    if (stopped) return;
    const port = Math.max(1024, Math.min(65535, Math.round(Number(settings.store.port) || 6469)));
    try {
        ws = new WebSocket(`ws://127.0.0.1:${port}`);
    } catch {
        scheduleReconnect();
        return;
    }

    ws.onopen = () => {
        emitSnapshot();
    };
    ws.onmessage = (ev) => {
        try {
            handleCommand(JSON.parse(String(ev.data)));
        } catch { /* ignore malformed */ }
    };
    ws.onclose = () => {
        ws = null;
        scheduleReconnect();
    };
    ws.onerror = () => {
        try { ws?.close(); } catch { /* ignore */ }
    };
}

export default definePlugin({
    name: "BallistaRPC",
    description: "Connects Vesktop, Equibop, Vencord, and Equicord directly to Ballista Stream Deck Discord controls over local WebSocket.",
    authors: [{ name: "oparada1988", id: 0n }],
    settings,

    start() {
        stopped = false;
        for (const [evName, fn] of FLUX_SUBS) {
            FluxDispatcher.subscribe(evName, fn);
        }
        connectWs();
    },

    stop() {
        stopped = true;
        if (reconnectTimer) {
            clearTimeout(reconnectTimer);
            reconnectTimer = null;
        }
        for (const [evName, fn] of FLUX_SUBS) {
            FluxDispatcher.unsubscribe(evName, fn);
        }
        try { ws?.close(); } catch { /* ignore */ }
        ws = null;
    },
});
