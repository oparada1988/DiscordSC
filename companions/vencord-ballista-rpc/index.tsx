/*
 * BallistaRPC — Official Vencord / Equicord Companion Plugin for Ballista
 *
 * Bridges third-party Discord clients (Vesktop, Equibop, Vencord, Equicord, Legcord)
 * to Ballista's native Rust Discord plugin over a local loopback WebSocket (127.0.0.1).
 *
 * Supports all 10 Ballista Discord actions with real-time 2-way state and zero OAuth2 setup:
 *   - Microphone Mute & Input Volume dial
 *   - Deafen & Output Volume dial
 *   - Push to Talk & Input Mode toggle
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
const GuildChannelStore = findStoreLazy("GuildChannelStore");
const SpeakingStore = findStoreLazy("SpeakingStore");
const ReadStateStore = findStoreLazy("ReadStateStore");
const SoundboardStore = findStoreLazy("SoundboardStore");

const ToggleSelfMuteMod = findByPropsLazy("toggleSelfMute");
const ToggleSelfDeafMod = findByPropsLazy("toggleSelfDeaf");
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
    return {
        mute,
        deaf,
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
    let online = 0;
    for (const ch of buildChannelsForGuild(guildId)) {
        const m = Number(ReadStateStore?.getMentionCount?.(ch.id) ?? 0);
        if (m > 0) unreads += m;
        else if (ReadStateStore?.hasUnread?.(ch.id)) unreads += 1;
    }
    const g: any = GuildStore?.getGuild?.(guildId);
    const pm = Number(g?.presenceCount ?? g?.approximatePresenceCount ?? 0);
    if (Number.isFinite(pm) && pm > 0) online = pm;
    return { unreads, online };
}

function emitSnapshot() {
    const guilds = buildGuilds();
    const active_voice = buildActiveVoice();
    const server_unreads: Record<string, number> = {};
    const server_online: Record<string, number> = {};
    for (const g of guilds) {
        const st = buildGuildStats(g.id);
        if (st.unreads > 0) server_unreads[g.id] = st.unreads;
        if (st.online > 0) server_online[g.id] = st.online;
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
        server_online,
    });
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
                const st = buildGuildStats(gid);
                send({ type: "server_stats", guild_id: gid, unreads: st.unreads, online: st.online });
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
        case "refresh_all":
        case "refresh_voice":
        case "refresh_guilds": {
            emitSnapshot();
            break;
        }
    }
}

const onVoiceChange = () => send({ type: "voice_settings", ...buildVoiceSettings() });
const onVoiceChannelChange = () => send({ type: "voice_channel", ...buildActiveVoice() });
const onSpeaking = (ev: any) => {
    const uid = String(ev?.userId ?? "");
    if (!uid) return;
    send({ type: "speaking", user_id: uid, speaking: Boolean(ev?.speakingFlags && ev.speakingFlags !== 0) });
};
const onGuildListChange = () => send({ type: "guilds", guilds: buildGuilds() });
const onMessageCreate = (ev: any) => {
    const msg = ev?.message;
    if (!msg?.author) return;
    const meId = String(UserStore?.getCurrentUser?.()?.id ?? "");
    if (String(msg.author.id) === meId) return;
    const ch = ChannelStore?.getChannel?.(msg.channel_id);
    const isDm = ch && (ch.type === 1 || ch.type === 3);
    const mentioned = Boolean(
        msg.mention_everyone ||
        (Array.isArray(msg.mentions) && msg.mentions.some((m: any) => String(m.id) === meId))
    );
    if (isDm || mentioned) {
        const av = msg.author.avatar
            ? `https://cdn.discordapp.com/avatars/${msg.author.id}/${msg.author.avatar}.png?size=128`
            : null;
        send({
            type: "notification",
            author_id: String(msg.author.id),
            channel_id: String(msg.channel_id || ""),
            username: String(msg.author.global_name || msg.author.globalName || msg.author.username || "User"),
            avatar_hash: msg.author.avatar ? String(msg.author.avatar) : null,
            icon_url: av,
            guild_id: ch?.guild_id ? String(ch.guild_id) : null,
        });
    }
    if (ch?.guild_id) {
        const gid = String(ch.guild_id);
        const st = buildGuildStats(gid);
        send({ type: "server_stats", guild_id: gid, unreads: st.unreads, online: st.online });
    }
};

const FLUX_SUBS: Array<[string, (ev: any) => void]> = [
    ["AUDIO_TOGGLE_SELF_MUTE", onVoiceChange],
    ["AUDIO_TOGGLE_SELF_DEAF", onVoiceChange],
    ["AUDIO_SET_MODE", onVoiceChange],
    ["AUDIO_SET_INPUT_VOLUME", onVoiceChange],
    ["AUDIO_SET_OUTPUT_VOLUME", onVoiceChange],
    ["MEDIA_ENGINE_SET_AUDIO_ENABLED", onVoiceChange],
    ["VOICE_STATE_UPDATES", onVoiceChannelChange],
    ["VOICE_CHANNEL_SELECT", onVoiceChannelChange],
    ["AUDIO_SET_LOCAL_VOLUME", onVoiceChannelChange],
    ["AUDIO_TOGGLE_LOCAL_MUTE", onVoiceChannelChange],
    ["SPEAKING", onSpeaking],
    ["MESSAGE_CREATE", onMessageCreate],
    ["GUILD_CREATE", onGuildListChange],
    ["GUILD_DELETE", onGuildListChange],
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
