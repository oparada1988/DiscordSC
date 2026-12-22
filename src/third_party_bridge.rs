use crate::discord_ipc::{
    save_server_stats, save_unread_notifications, CallParticipant, ChannelInfo, ClientMode,
    DiscordClient, DiscordNotification, DiscordUser, GuildInfo, IpcAction, ServerStatsPersist,
    SoundboardSound, UnreadNotification,
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMessage;

/// Universal in-page JavaScript bridge injected into third-party Electron/Chromium Discord clients
/// (Vesktop, Equibop, Legcord, ArmCord, Dorion, Discord Web) over Chrome DevTools Protocol (Option 1A).
///
/// Uses `window.Vencord.Webpack` when present (instant on Vesktop/Equibop) and gracefully falls back
/// to scanning `window.webpackChunkdiscord_app` on non-Vencord clients.
const BALLISTA_CDP_BRIDGE_JS: &str = r#"(function() {
  if (typeof window.__ballistaDiscordCleanup === "function") {
    try { window.__ballistaDiscordCleanup(); } catch (_) {}
  }

  function emit(obj) {
    try {
      if (typeof window.__ballistaDiscordEmit === "function") {
        window.__ballistaDiscordEmit(JSON.stringify(obj));
      }
    } catch (_) {}
  }

  function emitLog(level, message) {
    emit({ type: "bridge_log", level: String(level || "info"), message: String(message || "") });
  }

  function scanWebpackChunk() {
    let wpRequire = null;
    try {
      const chunk = window.webpackChunkdiscord_app;
      if (Array.isArray(chunk)) {
        const sym = Symbol("ballista_wp");
        chunk.push([[sym], {}, (req) => { wpRequire = req; }]);
        chunk.pop();
      }
    } catch (_) {}

    const modules = [];
    const seen = new Set();
    const pushMod = (m) => {
      if (!m || (typeof m !== "object" && typeof m !== "function")) return;
      if (seen.has(m)) return;
      seen.add(m);
      modules.push(m);
    };

    if (wpRequire && wpRequire.c) {
      for (const k of Object.keys(wpRequire.c)) {
        let exp = null;
        try { exp = wpRequire.c[k]?.exports; } catch (_) { continue; }
        if (!exp) continue;
        pushMod(exp);
        if (typeof exp === "object") {
          try {
            for (const key of Object.keys(exp)) {
              let sub = null;
              try { sub = exp[key]; } catch (_) { continue; }
              if (sub && (typeof sub === "object" || typeof sub === "function")) {
                pushMod(sub);
              }
            }
          } catch (_) {}
        }
      }
    }
    return modules;
  }

  let cachedChunkModules = null;
  function getChunkModules(forceRescan) {
    if (forceRescan || !cachedChunkModules || cachedChunkModules.length === 0) {
      cachedChunkModules = scanWebpackChunk();
    }
    return cachedChunkModules;
  }

  function createWebpackHelper() {
    const hasVencord = Boolean(window.Vencord && window.Vencord.Webpack);
    const W = hasVencord ? window.Vencord.Webpack : null;

    const findStore = (name, forceRescan) => {
      if (W) {
        try {
          const s = W.findStore ? W.findStore(name) : null;
          if (s) return s;
        } catch (_) {}
      }
      const mods = getChunkModules(forceRescan);
      for (const m of mods) {
        try {
          if (m && typeof m.getName === "function" && m.getName() === name) return m;
          if (m && m._dispatchToken && m.constructor && m.constructor.displayName === name) return m;
        } catch (_) {}
      }
      return null;
    };

    const findByProps = (props, forceRescan) => {
      if (W && typeof W.findByProps === "function") {
        try {
          const hit = W.findByProps(...props);
          if (hit) return hit;
        } catch (_) {}
      }
      const mods = getChunkModules(forceRescan);
      for (const m of mods) {
        try {
          if (m && props.every((p) => m[p] !== undefined)) return m;
        } catch (_) {}
      }
      return null;
    };

    return {
      findStore,
      findByProps,
      common: (W && W.Common) || {},
      isVencord: hasVencord,
    };
  }

  const wp = createWebpackHelper();
  let FluxDispatcher = null;
  let MediaEngineStore = null;
  let ToggleSelfMuteMod = null;
  let ToggleSelfDeafMod = null;
  let SetModeMod = null;
  let SetInputVolMod = null;
  let SetOutputVolMod = null;
  let SetLocalVolMod = null;
  let ToggleLocalMuteMod = null;
  let UserStore = null;
  let GuildStore = null;
  let ChannelStore = null;
  let GuildChannelStore = null;
  let SelectedChannelStore = null;
  let VoiceStateStore = null;
  let GuildMemberStore = null;
  let SpeakingStore = null;
  let ReadStateStore = null;
  let SoundboardStore = null;
  let SoundboardActions = null;
  let VoiceChannelMod = null;
  let TextChannelMod = null;
  let NavigationRouter = null;
  let RestAPI = null;

  function resolveModules(forceRescan) {
    if (!FluxDispatcher) FluxDispatcher = wp.common.FluxDispatcher || wp.findByProps(["dispatch", "subscribe"], forceRescan);
    if (!MediaEngineStore) MediaEngineStore = wp.findStore("MediaEngineStore", forceRescan) || wp.findByProps(["isSelfMute", "isSelfDeaf"], forceRescan);
    if (!ToggleSelfMuteMod) ToggleSelfMuteMod = wp.findByProps(["toggleSelfMute"], forceRescan);
    if (!ToggleSelfDeafMod) ToggleSelfDeafMod = wp.findByProps(["toggleSelfDeaf"], forceRescan);
    if (!SetModeMod) SetModeMod = wp.findByProps(["setMode", "setInputVolume"], forceRescan) || wp.findByProps(["setMode"], forceRescan);
    if (!SetInputVolMod) SetInputVolMod = wp.findByProps(["setInputVolume"], forceRescan);
    if (!SetOutputVolMod) SetOutputVolMod = wp.findByProps(["setOutputVolume"], forceRescan);
    if (!SetLocalVolMod) SetLocalVolMod = wp.findByProps(["setLocalVolume"], forceRescan);
    if (!ToggleLocalMuteMod) ToggleLocalMuteMod = wp.findByProps(["toggleLocalMute"], forceRescan);
    if (!UserStore) UserStore = wp.common.UserStore || wp.findStore("UserStore", forceRescan) || wp.findByProps(["getCurrentUser", "getUser"], forceRescan);
    if (!GuildStore) GuildStore = wp.common.GuildStore || wp.findStore("GuildStore", forceRescan) || wp.findByProps(["getGuilds", "getGuild"], forceRescan);
    if (!ChannelStore) ChannelStore = wp.common.ChannelStore || wp.findStore("ChannelStore", forceRescan) || wp.findByProps(["getChannel"], forceRescan);
    if (!GuildChannelStore) GuildChannelStore = wp.findStore("GuildChannelStore", forceRescan) || wp.findByProps(["getChannels", "getDefaultChannel"], forceRescan);
    if (!SelectedChannelStore) SelectedChannelStore = wp.common.SelectedChannelStore || wp.findStore("SelectedChannelStore", forceRescan) || wp.findByProps(["getVoiceChannelId", "getChannelId"], forceRescan);
    if (!VoiceStateStore) VoiceStateStore = wp.common.VoiceStateStore || wp.findStore("VoiceStateStore", forceRescan) || wp.findByProps(["getVoiceStatesForChannel"], forceRescan);
    if (!GuildMemberStore) GuildMemberStore = wp.common.GuildMemberStore || wp.findStore("GuildMemberStore", forceRescan) || wp.findByProps(["getNick"], forceRescan);
    if (!SpeakingStore) SpeakingStore = wp.findStore("SpeakingStore", forceRescan) || wp.findByProps(["isSpeaking"], forceRescan);
    if (!ReadStateStore) ReadStateStore = wp.findStore("ReadStateStore", forceRescan) || wp.findByProps(["getMentionCount", "hasUnread"], forceRescan);
    if (!SoundboardStore) SoundboardStore = wp.findStore("SoundboardStore", forceRescan) || wp.findByProps(["getSoundsForGuild"], forceRescan);
    if (!SoundboardActions) SoundboardActions = wp.findByProps(["maybeFetchSoundboardSounds"], forceRescan) || wp.findByProps(["playSound"], forceRescan);
    if (!VoiceChannelMod) VoiceChannelMod = wp.findByProps(["selectVoiceChannel"], forceRescan);
    if (!TextChannelMod) TextChannelMod = wp.findByProps(["selectChannel"], forceRescan);
    if (!NavigationRouter) NavigationRouter = wp.common.NavigationRouter || wp.findByProps(["transitionTo"], forceRescan);
    if (!RestAPI) RestAPI = wp.common.RestAPI || wp.findByProps(["get", "post", "patch"], forceRescan);
  }

  resolveModules(false);

  function buildUser(u) {
    if (!u) return { id: "", username: "", global_name: "", avatar: null };
    return {
      id: String(u.id || ""),
      username: String(u.username || ""),
      global_name: String(u.globalName || u.global_name || ""),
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
    } catch (_) {}
    const input_mode = rawMode.toUpperCase().includes("PUSH") ? "PUSH_TO_TALK" : "VOICE_ACTIVITY";
    let input_volume = 100.0;
    let output_volume = 100.0;
    try {
      const iv = Number(MediaEngineStore?.getInputVolume?.());
      if (Number.isFinite(iv)) input_volume = Math.max(0, Math.min(100, iv));
      const ov = Number(MediaEngineStore?.getOutputVolume?.());
      if (Number.isFinite(ov)) output_volume = Math.max(0, Math.min(200, ov));
    } catch (_) {}
    return { mute, deaf, input_mode, input_volume, output_volume };
  }

  function buildGuilds() {
    const out = [];
    try {
      const raw = GuildStore?.getGuilds?.();
      if (raw) {
        const list = Array.isArray(raw) ? raw : Object.values(raw);
        for (const g of list) {
          if (!g || !g.id) continue;
          const id = String(g.id);
          const icon = g.icon ? `https://cdn.discordapp.com/icons/${id}/${g.icon}.png?size=128` : null;
          out.push({ id, name: String(g.name || "Server"), icon_url: icon });
        }
      }
    } catch (_) {}
    out.sort((a, b) => a.name.toLowerCase().localeCompare(b.name.toLowerCase()));
    return out;
  }

  function buildChannelsForGuild(guildId) {
    const out = [];
    const seen = new Set();
    try {
      const gch = GuildChannelStore?.getChannels?.(guildId);
      if (gch) {
        for (const bucket of [gch.SELECTABLE, gch.VOCAL]) {
          if (!Array.isArray(bucket)) continue;
          for (const item of bucket) {
            const ch = item?.channel || item;
            if (!ch || !ch.id || seen.has(String(ch.id))) continue;
            seen.add(String(ch.id));
            out.push({
              id: String(ch.id),
              name: String(ch.name || "channel"),
              kind: Number(ch.type ?? 0),
            });
          }
        }
      }
      if (out.length === 0 && ChannelStore?.getMutableBasicGuildChannelsForGuild) {
        const map = ChannelStore.getMutableBasicGuildChannelsForGuild(guildId) || {};
        for (const ch of Object.values(map)) {
          if (!ch || !ch.id || seen.has(String(ch.id))) continue;
          seen.add(String(ch.id));
          out.push({
            id: String(ch.id),
            name: String(ch.name || "channel"),
            kind: Number(ch.type ?? 0),
          });
        }
      }
    } catch (_) {}
    out.sort((a, b) => a.name.toLowerCase().localeCompare(b.name.toLowerCase()));
    return out;
  }

  function buildSoundsForGuild(guildId) {
    const out = [];
    try {
      const raw = SoundboardStore?.getSoundsForGuild?.(guildId)
        || SoundboardStore?.getSounds?.()?.get?.(guildId)
        || [];
      const iter = Array.isArray(raw) ? raw : Array.from(raw || []);
      for (const s of iter) {
        if (!s) continue;
        const sid = String(s.soundId || s.sound_id || s.id || "");
        if (!sid) continue;
        out.push({
          sound_id: sid,
          name: String(s.name || "Sound"),
          source_guild_id: s.guildId ? String(s.guildId) : (guildId || null),
          emoji_id: s.emojiId ? String(s.emojiId) : null,
          emoji_name: s.emojiName ? String(s.emojiName) : null,
        });
      }
    } catch (_) {}
    out.sort((a, b) => a.name.toLowerCase().localeCompare(b.name.toLowerCase()));
    return out;
  }

  function buildActiveVoice() {
    let channelId = null;
    try { channelId = SelectedChannelStore?.getVoiceChannelId?.() || null; } catch (_) {}
    if (!channelId) {
      return { channel_id: null, guild_id: null, channel_name: "", participants: [], speaking_users: [] };
    }
    const ch = ChannelStore?.getChannel?.(channelId);
    const guildId = ch?.guild_id ? String(ch.guild_id) : null;
    const channelName = String(ch?.name || "Voice");
    const meId = String(UserStore?.getCurrentUser?.()?.id || "");
    const participants = [];
    const speaking_users = [];
    try {
      const states = VoiceStateStore?.getVoiceStatesForChannel?.(channelId) || {};
      const list = Array.isArray(states) ? states : Object.values(states);
      for (const vs of list) {
        const uid = String(vs?.userId || vs?.user_id || "");
        if (!uid) continue;
        let isSpeaking = false;
        try { isSpeaking = Boolean(SpeakingStore?.isSpeaking?.(uid)); } catch (_) {}
        if (isSpeaking) speaking_users.push(uid);
        if (uid === meId) continue;
        const u = UserStore?.getUser?.(uid);
        const nick = guildId ? (GuildMemberStore?.getNick?.(guildId, uid) || "") : "";
        const username = String(u?.username || uid);
        const displayName = String(nick || u?.globalName || u?.global_name || username);
        let vol = 100;
        let localMute = false;
        try {
          const v = Number(MediaEngineStore?.getLocalVolume?.(uid));
          if (Number.isFinite(v)) vol = Math.round(Math.max(0, Math.min(200, v)));
          localMute = Boolean(MediaEngineStore?.isLocalMute?.(uid));
        } catch (_) {}
        participants.push({
          user_id: uid,
          username,
          display_name: displayName,
          avatar_hash: u?.avatar ? String(u.avatar) : null,
          volume: vol,
          mute: localMute,
          is_bot: Boolean(u?.bot),
          suppressed: Boolean(vs?.suppress || vs?.selfMute || vs?.mute),
        });
      }
    } catch (_) {}
    participants.sort((a, b) => a.display_name.toLowerCase().localeCompare(b.display_name.toLowerCase()));
    return {
      channel_id: String(channelId),
      guild_id: guildId,
      channel_name: channelName,
      participants,
      speaking_users,
    };
  }

  function buildGuildStats(guildId) {
    let unreads = 0;
    let online = 0;
    try {
      if (ReadStateStore?.getMentionCount) {
        const chs = buildChannelsForGuild(guildId);
        for (const ch of chs) {
          const m = Number(ReadStateStore.getMentionCount(ch.id) || 0);
          if (m > 0) unreads += m;
          else if (ReadStateStore.hasUnread?.(ch.id)) unreads += 1;
        }
      }
      const g = GuildStore?.getGuild?.(guildId);
      const pm = Number(g?.presenceCount || g?.approximatePresenceCount || 0);
      if (Number.isFinite(pm) && pm > 0) online = pm;
    } catch (_) {}
    return { unreads, online };
  }

  function emitSnapshot() {
    resolveModules(false);
    const me = buildUser(UserStore?.getCurrentUser?.());
    const voice = buildVoiceSettings();
    const guilds = buildGuilds();
    const active_voice = buildActiveVoice();
    const server_unreads = {};
    const server_online = {};
    for (const g of guilds) {
      const st = buildGuildStats(g.id);
      if (st.unreads > 0) server_unreads[g.id] = st.unreads;
      if (st.online > 0) server_online[g.id] = st.online;
    }
    emitLog(
      "info",
      `snapshot vencord=${wp.isVencord} user=${me.username || "none"} guilds=${guilds.length} mods={disp:${Boolean(FluxDispatcher)},media:${Boolean(MediaEngineStore)},mute:${Boolean(ToggleSelfMuteMod)},deaf:${Boolean(ToggleSelfDeafMod)},inVol:${Boolean(SetInputVolMod)},outVol:${Boolean(SetOutputVolMod)},vc:${Boolean(VoiceChannelMod)},nav:${Boolean(NavigationRouter)},rest:${Boolean(RestAPI)}}`
    );
    emit({
      type: "state_snapshot",
      client: wp.isVencord ? "Vesktop / Vencord (CDP)" : "Discord Web / Electron (CDP)",
      user: me,
      voice,
      guilds,
      active_voice,
      speaking_users: active_voice.speaking_users,
      server_unreads,
      server_online,
    });
  }

  const handlers = {};
  const onVoiceChange = () => emit({ type: "voice_settings", ...buildVoiceSettings() });
  const onVoiceChannelChange = () => {
    const av = buildActiveVoice();
    emit({ type: "voice_channel", ...av });
  };
  const onSpeaking = (ev) => {
    const uid = String(ev?.userId || "");
    if (!uid) return;
    const speaking = Boolean(ev?.speakingFlags && ev.speakingFlags !== 0);
    emit({ type: "speaking", user_id: uid, speaking });
  };
  const onMessageCreate = (ev) => {
    try {
      const msg = ev?.message;
      if (!msg || !msg.author) return;
      const meId = String(UserStore?.getCurrentUser?.()?.id || "");
      if (String(msg.author.id) === meId) return;
      const ch = ChannelStore?.getChannel?.(msg.channel_id);
      const isDm = ch && (ch.type === 1 || ch.type === 3);
      const mentioned = Boolean(
        msg.mention_everyone ||
        (Array.isArray(msg.mentions) && msg.mentions.some((m) => String(m.id) === meId))
      );
      if (isDm || mentioned) {
        const av = msg.author.avatar
          ? `https://cdn.discordapp.com/avatars/${msg.author.id}/${msg.author.avatar}.png?size=128`
          : null;
        emit({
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
        emit({ type: "server_stats", guild_id: gid, unreads: st.unreads, online: st.online });
      }
    } catch (_) {}
  };
  const onGuildListChange = () => emit({ type: "guilds", guilds: buildGuilds() });

  let subscribed = false;
  function ensureSubscribed() {
    if (subscribed || !FluxDispatcher || typeof FluxDispatcher.subscribe !== "function") return;
    const subs = [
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
    for (const [evName, fn] of subs) {
      try {
        FluxDispatcher.subscribe(evName, fn);
        handlers[evName] = fn;
      } catch (_) {}
    }
    subscribed = true;
  }
  ensureSubscribed();

  window.__ballistaDiscordCmd = function(cmd) {
    try {
      if (!cmd || typeof cmd !== "object") return;
      if (!ToggleSelfMuteMod || !VoiceChannelMod || !FluxDispatcher || !MediaEngineStore) {
        resolveModules(true);
      }
      ensureSubscribed();
      switch (cmd.type) {
        case "set_voice_mute": {
          const desired = Boolean(cmd.mute);
          const hasState = typeof MediaEngineStore?.isSelfMute === "function";
          const cur = hasState ? Boolean(MediaEngineStore.isSelfMute()) : !desired;
          if (cur !== desired) {
            if (typeof ToggleSelfMuteMod?.toggleSelfMute === "function") {
              ToggleSelfMuteMod.toggleSelfMute();
            } else if (typeof FluxDispatcher?.dispatch === "function") {
              FluxDispatcher.dispatch({ type: "AUDIO_TOGGLE_SELF_MUTE", context: "default", playSoundEffect: true });
            } else {
              emitLog("warn", "set_voice_mute failed: neither toggleSelfMute nor FluxDispatcher resolved");
            }
          }
          setTimeout(onVoiceChange, 60);
          break;
        }
        case "set_voice_deaf": {
          const desired = Boolean(cmd.deaf);
          const hasState = typeof MediaEngineStore?.isSelfDeaf === "function";
          const cur = hasState ? Boolean(MediaEngineStore.isSelfDeaf()) : !desired;
          if (cur !== desired) {
            if (typeof ToggleSelfDeafMod?.toggleSelfDeaf === "function") {
              ToggleSelfDeafMod.toggleSelfDeaf();
            } else if (typeof FluxDispatcher?.dispatch === "function") {
              FluxDispatcher.dispatch({ type: "AUDIO_TOGGLE_SELF_DEAF", context: "default", playSoundEffect: true });
            } else {
              emitLog("warn", "set_voice_deaf failed: neither toggleSelfDeaf nor FluxDispatcher resolved");
            }
          }
          setTimeout(onVoiceChange, 60);
          break;
        }
        case "set_voice_input_mode": {
          const mode = String(cmd.mode || "VOICE_ACTIVITY");
          const opts = MediaEngineStore?.getModeOptions?.() || {};
          if (typeof SetModeMod?.setMode === "function") {
            SetModeMod.setMode(mode, opts);
          } else if (typeof FluxDispatcher?.dispatch === "function") {
            FluxDispatcher.dispatch({ type: "AUDIO_SET_MODE", context: "default", mode, options: opts });
          } else {
            emitLog("warn", "set_voice_input_mode failed: setMode & FluxDispatcher unresolved");
          }
          setTimeout(onVoiceChange, 60);
          break;
        }
        case "set_input_volume": {
          const vol = Number(cmd.volume ?? 100);
          if (typeof SetInputVolMod?.setInputVolume === "function") {
            SetInputVolMod.setInputVolume(vol);
          } else if (typeof FluxDispatcher?.dispatch === "function") {
            FluxDispatcher.dispatch({ type: "AUDIO_SET_INPUT_VOLUME", volume: vol });
          } else {
            emitLog("warn", "set_input_volume failed: setInputVolume & FluxDispatcher unresolved");
          }
          setTimeout(onVoiceChange, 60);
          break;
        }
        case "set_output_volume": {
          const vol = Number(cmd.volume ?? 100);
          if (typeof SetOutputVolMod?.setOutputVolume === "function") {
            SetOutputVolMod.setOutputVolume(vol);
          } else if (typeof FluxDispatcher?.dispatch === "function") {
            FluxDispatcher.dispatch({ type: "AUDIO_SET_OUTPUT_VOLUME", volume: vol });
          } else {
            emitLog("warn", "set_output_volume failed: setOutputVolume & FluxDispatcher unresolved");
          }
          setTimeout(onVoiceChange, 60);
          break;
        }
        case "select_voice_channel": {
          const cid = cmd.channel_id ? String(cmd.channel_id) : null;
          if (typeof VoiceChannelMod?.selectVoiceChannel === "function") {
            VoiceChannelMod.selectVoiceChannel(cid);
          } else {
            emitLog("warn", "select_voice_channel failed: selectVoiceChannel unresolved");
          }
          setTimeout(onVoiceChannelChange, 120);
          break;
        }
        case "select_text_channel": {
          const cid = String(cmd.channel_id || "");
          if (!cid) break;
          const ch = ChannelStore?.getChannel?.(cid);
          const gid = ch?.guild_id ? String(ch.guild_id) : "@me";
          if (typeof NavigationRouter?.transitionTo === "function") {
            NavigationRouter.transitionTo(`/channels/${gid}/${cid}`);
          } else if (typeof TextChannelMod?.selectChannel === "function") {
            TextChannelMod.selectChannel({ guildId: gid === "@me" ? null : gid, channelId: cid });
          } else {
            emitLog("warn", "select_text_channel failed: transitionTo & selectChannel unresolved");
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
            } else if (typeof FluxDispatcher?.dispatch === "function") {
              FluxDispatcher.dispatch({ type: "AUDIO_SET_LOCAL_VOLUME", userId: uid, volume: v, context: "default" });
            }
          }
          if (cmd.mute !== undefined && cmd.mute !== null) {
            const desiredMute = Boolean(cmd.mute);
            const cur = Boolean(MediaEngineStore?.isLocalMute?.(uid));
            if (cur !== desiredMute) {
              if (typeof ToggleLocalMuteMod?.toggleLocalMute === "function") {
                ToggleLocalMuteMod.toggleLocalMute(uid, "default");
              } else if (typeof FluxDispatcher?.dispatch === "function") {
                FluxDispatcher.dispatch({ type: "AUDIO_TOGGLE_LOCAL_MUTE", userId: uid, context: "default" });
              }
            }
          }
          setTimeout(onVoiceChannelChange, 60);
          break;
        }
        case "fetch_guild_channels": {
          const gid = String(cmd.guild_id || "");
          if (gid) emit({ type: "channels", guild_id: gid, channels: buildChannelsForGuild(gid) });
          break;
        }
        case "fetch_guild_sounds": {
          const gid = String(cmd.guild_id || "");
          if (gid) {
            try { SoundboardActions?.maybeFetchSoundboardSounds?.(); } catch (_) {}
            emit({ type: "sounds", guild_id: gid, sounds: buildSoundsForGuild(gid) });
          }
          break;
        }
        case "fetch_guild_stats": {
          const gid = String(cmd.guild_id || "");
          if (gid) {
            const st = buildGuildStats(gid);
            emit({ type: "server_stats", guild_id: gid, unreads: st.unreads, online: st.online });
          }
          break;
        }
        case "play_soundboard": {
          const slot = String(cmd.slot || "");
          const soundId = String(cmd.sound_id || "");
          const guildId = String(cmd.guild_id || "");
          const vcId = SelectedChannelStore?.getVoiceChannelId?.() || null;
          if (!vcId) {
            emit({ type: "soundboard_result", slot, ok: false, label: "Join Voice First" });
            break;
          }
          if (RestAPI?.post) {
            const body = { sound_id: soundId };
            if (guildId) body.source_guild_id = guildId;
            RestAPI.post({
              url: `/channels/${vcId}/send-soundboard-sound`,
              body,
            }).then(() => {
              emit({ type: "soundboard_result", slot, ok: true, label: null });
            }).catch((err) => {
              const msg = err?.body?.message || "Failed";
              emit({ type: "soundboard_result", slot, ok: false, label: String(msg).slice(0, 22) });
            });
          } else {
            emitLog("warn", "play_soundboard failed: RestAPI.post unresolved");
            emit({ type: "soundboard_result", slot, ok: false, label: "Unavailable" });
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
    } catch (err) {
      emitLog("warn", `cmd ${cmd?.type} threw: ${err?.message || err}`);
    }
  };

  window.__ballistaDiscordCleanup = function() {
    if (FluxDispatcher && typeof FluxDispatcher.unsubscribe === "function") {
      for (const [evName, fn] of Object.entries(handlers)) {
        try { FluxDispatcher.unsubscribe(evName, fn); } catch (_) {}
      }
    }
    delete window.__ballistaDiscordCmd;
  };

  emitSnapshot();
})();"#;

#[derive(Debug, Deserialize)]
struct CdpTarget {
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "webSocketDebuggerUrl", default)]
    ws_url: String,
}

/// Picks the best Discord Web page target from a Chrome DevTools `/json/list` response.
pub fn select_discord_cdp_target(targets_json: &str) -> Option<String> {
    let targets: Vec<CdpTarget> = serde_json::from_str(targets_json).ok()?;
    // First pass: exact discord.com renderer page
    for t in &targets {
        if t.r#type == "page"
            && !t.ws_url.is_empty()
            && (t.url.contains("discord.com") || t.url.contains("discordapp.com"))
        {
            return Some(t.ws_url.clone());
        }
    }
    // Second pass: Vesktop / Equibop / Legcord / ArmCord titled page
    for t in &targets {
        if t.r#type == "page" && !t.ws_url.is_empty() {
            let low = t.title.to_lowercase();
            if low.contains("discord")
                || low.contains("vesktop")
                || low.contains("equibop")
                || low.contains("legcord")
                || low.contains("armcord")
            {
                return Some(t.ws_url.clone());
            }
        }
    }
    None
}

/// Converts a Ballista `IpcAction` into our unified third-party JSON bridge command payload.
pub fn ipc_action_to_bridge_cmd(action: &IpcAction) -> Option<Value> {
    match action {
        IpcAction::SendRaw { cmd, args, .. } => {
            let a = args.as_ref();
            match cmd.as_str() {
                "SET_VOICE_SETTINGS" => {
                    if let Some(m) = a.and_then(|v| v.get("mute")).and_then(|v| v.as_bool()) {
                        return Some(json!({ "type": "set_voice_mute", "mute": m }));
                    }
                    if let Some(d) = a.and_then(|v| v.get("deaf")).and_then(|v| v.as_bool()) {
                        return Some(json!({ "type": "set_voice_deaf", "deaf": d }));
                    }
                    if let Some(mt) = a
                        .and_then(|v| v.get("mode"))
                        .and_then(|v| v.get("type"))
                        .and_then(|v| v.as_str())
                    {
                        return Some(json!({ "type": "set_voice_input_mode", "mode": mt }));
                    }
                    if let Some(iv) = a
                        .and_then(|v| v.get("input"))
                        .and_then(|v| v.get("volume"))
                        .and_then(|v| v.as_f64())
                    {
                        return Some(json!({ "type": "set_input_volume", "volume": iv }));
                    }
                    if let Some(ov) = a
                        .and_then(|v| v.get("output"))
                        .and_then(|v| v.get("volume"))
                        .and_then(|v| v.as_f64())
                    {
                        return Some(json!({ "type": "set_output_volume", "volume": ov }));
                    }
                    None
                }
                "SELECT_VOICE_CHANNEL" => {
                    let cid = a
                        .and_then(|v| v.get("channel_id"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    Some(json!({ "type": "select_voice_channel", "channel_id": cid }))
                }
                "SELECT_TEXT_CHANNEL" => {
                    let cid = a.and_then(|v| v.get("channel_id")).and_then(|v| v.as_str())?;
                    Some(json!({ "type": "select_text_channel", "channel_id": cid }))
                }
                "SET_USER_VOICE_SETTINGS" => {
                    let uid = a.and_then(|v| v.get("user_id")).and_then(|v| v.as_str())?;
                    let mut map = serde_json::Map::new();
                    map.insert("type".into(), json!("set_user_voice_settings"));
                    map.insert("user_id".into(), json!(uid));
                    if let Some(v) = a.and_then(|x| x.get("volume")).and_then(|x| x.as_u64()) {
                        map.insert("volume".into(), json!(v));
                    }
                    if let Some(m) = a.and_then(|x| x.get("mute")).and_then(|x| x.as_bool()) {
                        map.insert("mute".into(), json!(m));
                    }
                    Some(Value::Object(map))
                }
                "GET_SELECTED_VOICE_CHANNEL" => Some(json!({ "type": "refresh_voice" })),
                "GET_GUILDS" => Some(json!({ "type": "refresh_guilds" })),
                "GET_CHANNELS" => {
                    let gid = a.and_then(|v| v.get("guild_id")).and_then(|v| v.as_str())?;
                    Some(json!({ "type": "fetch_guild_channels", "guild_id": gid }))
                }
                "GET_SOUNDBOARD_SOUNDS" => {
                    let gid = a.and_then(|v| v.get("guild_id")).and_then(|v| v.as_str())?;
                    Some(json!({ "type": "fetch_guild_sounds", "guild_id": gid }))
                }
                _ => None,
            }
        }
        IpcAction::PlaySoundboard {
            slot,
            sound_id,
            guild_id,
        } => Some(json!({
            "type": "play_soundboard",
            "slot": slot,
            "sound_id": sound_id,
            "guild_id": guild_id,
        })),
        IpcAction::RefreshGuildStats { guild_id } => {
            Some(json!({ "type": "fetch_guild_stats", "guild_id": guild_id }))
        }
        IpcAction::Reconnect | IpcAction::AuthorizeNow => None,
    }
}

fn parse_bridge_user(v: &Value) -> DiscordUser {
    DiscordUser {
        id: v
            .get("id")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        username: v
            .get("username")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        global_name: v
            .get("global_name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        avatar: v
            .get("avatar")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string()),
    }
}

fn parse_bridge_guilds(arr: &[Value]) -> Vec<GuildInfo> {
    let mut out: Vec<GuildInfo> = arr
        .iter()
        .filter_map(|g| {
            let id = g.get("id")?.as_str()?.to_string();
            let name = g
                .get("name")
                .and_then(|x| x.as_str())
                .unwrap_or("Server")
                .to_string();
            let icon_url = g
                .get("icon_url")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            Some(GuildInfo { id, name, icon_url })
        })
        .collect();
    out.sort_by_key(|g| g.name.to_lowercase());
    out
}

fn parse_bridge_channels(arr: &[Value]) -> Vec<ChannelInfo> {
    let mut out: Vec<ChannelInfo> = arr
        .iter()
        .filter_map(|c| {
            let id = c.get("id")?.as_str()?.to_string();
            let name = c
                .get("name")
                .and_then(|x| x.as_str())
                .unwrap_or("channel")
                .to_string();
            let kind = c.get("kind").and_then(|x| x.as_u64()).unwrap_or(0);
            Some(ChannelInfo { id, name, kind })
        })
        .collect();
    out.sort_by_key(|c| c.name.to_lowercase());
    out
}

fn parse_bridge_sounds(arr: &[Value]) -> Vec<SoundboardSound> {
    let mut out: Vec<SoundboardSound> = arr
        .iter()
        .filter_map(|s| {
            let sound_id = s.get("sound_id")?.as_str()?.to_string();
            let name = s
                .get("name")
                .and_then(|x| x.as_str())
                .unwrap_or("Sound")
                .to_string();
            Some(SoundboardSound {
                sound_id,
                name,
                source_guild_id: s
                    .get("source_guild_id")
                    .and_then(|x| x.as_str())
                    .filter(|x| !x.is_empty())
                    .map(|x| x.to_string()),
                emoji_id: s
                    .get("emoji_id")
                    .and_then(|x| x.as_str())
                    .filter(|x| !x.is_empty())
                    .map(|x| x.to_string()),
                emoji_name: s
                    .get("emoji_name")
                    .and_then(|x| x.as_str())
                    .filter(|x| !x.is_empty())
                    .map(|x| x.to_string()),
            })
        })
        .collect();
    out.sort_by_key(|s| s.name.to_lowercase());
    out
}

fn parse_bridge_participants(arr: &[Value]) -> Vec<CallParticipant> {
    let mut out: Vec<CallParticipant> = arr
        .iter()
        .filter_map(|p| {
            let user_id = p.get("user_id")?.as_str()?.to_string();
            let username = p
                .get("username")
                .and_then(|x| x.as_str())
                .unwrap_or(&user_id)
                .to_string();
            let display_name = p
                .get("display_name")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&username)
                .to_string();
            Some(CallParticipant {
                user_id,
                username,
                display_name,
                avatar_hash: p
                    .get("avatar_hash")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string()),
                volume: p.get("volume").and_then(|x| x.as_u64()).unwrap_or(100).min(200) as u32,
                mute: p.get("mute").and_then(|x| x.as_bool()).unwrap_or(false),
                is_bot: p.get("is_bot").and_then(|x| x.as_bool()).unwrap_or(false),
                suppressed: p.get("suppressed").and_then(|x| x.as_bool()).unwrap_or(false),
            })
        })
        .collect();
    out.sort_by_key(|p| p.display_name.to_lowercase());
    out
}

/// Applies any incoming unified third-party bridge message (from either Option 1A CDP or
/// Option 1B `BallistaRPC` WebSocket) into `DiscordClient::state` and emits matching UI notifications.
pub fn apply_bridge_message(client: &DiscordClient, msg: &Value, default_client_label: &str) {
    let kind = msg.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match kind {
        "state_snapshot" | "hello" => {
            let label = msg
                .get("client")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(default_client_label)
                .to_string();

            let (became_online, persist_stats) = {
                let mut st = client.state.write().unwrap();
                let was_online = st.is_online();
                st.connected = true;
                st.authenticated = true;
                st.authorizing = false;
                st.client_label = label.clone();

                if let Some(u) = msg.get("user") {
                    st.user = parse_bridge_user(u);
                }
                if let Some(v) = msg.get("voice") {
                    if let Some(m) = v.get("mute").and_then(|x| x.as_bool()) {
                        st.mute = m;
                    }
                    if let Some(d) = v.get("deaf").and_then(|x| x.as_bool()) {
                        st.deaf = d;
                    }
                    if let Some(im) = v.get("input_mode").and_then(|x| x.as_str()) {
                        st.input_mode = im.to_string();
                    }
                    if let Some(iv) = v.get("input_volume").and_then(|x| x.as_f64()) {
                        st.input_volume = iv.clamp(0.0, 100.0);
                    }
                    if let Some(ov) = v.get("output_volume").and_then(|x| x.as_f64()) {
                        st.output_volume = ov.clamp(0.0, 200.0);
                    }
                }
                if let Some(arr) = msg.get("guilds").and_then(|x| x.as_array()) {
                    st.guilds = parse_bridge_guilds(arr);
                }
                if let Some(ch_map) = msg.get("guild_channels").and_then(|x| x.as_object()) {
                    for (gid, val) in ch_map {
                        if let Some(arr) = val.as_array() {
                            st.guild_channels
                                .insert(gid.clone(), parse_bridge_channels(arr));
                        }
                    }
                }
                if let Some(snd_map) = msg.get("guild_sounds").and_then(|x| x.as_object()) {
                    st.soundboard_rpc_unsupported = false;
                    for (gid, val) in snd_map {
                        if let Some(arr) = val.as_array() {
                            st.guild_sounds.insert(gid.clone(), parse_bridge_sounds(arr));
                        }
                    }
                }
                if let Some(av) = msg.get("active_voice") {
                    st.active_voice_channel_id = av
                        .get("channel_id")
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string());
                    st.active_voice_guild_id = av
                        .get("guild_id")
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string());
                    st.active_voice_channel_name = av
                        .get("channel_name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                    st.participants = av
                        .get("participants")
                        .and_then(|x| x.as_array())
                        .map(|a| parse_bridge_participants(a))
                        .unwrap_or_default();
                }
                if let Some(sp) = msg.get("speaking_users").and_then(|x| x.as_array()) {
                    st.speaking_users = sp
                        .iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect::<HashSet<_>>();
                }
                let mut stats_dirty = false;
                if let Some(um) = msg.get("server_unreads").and_then(|x| x.as_object()) {
                    for (gid, val) in um {
                        if let Some(n) = val.as_u64() {
                            st.server_unreads.insert(gid.clone(), n as u32);
                            stats_dirty = true;
                        }
                    }
                }
                if let Some(om) = msg.get("server_online").and_then(|x| x.as_object()) {
                    for (gid, val) in om {
                        if let Some(n) = val.as_u64() {
                            st.server_online.insert(gid.clone(), n as u32);
                            stats_dirty = true;
                        }
                    }
                }
                let uname = st.user.display_name().to_string();
                st.status_message = format!("Connected via {label} as {uname}");
                let snap = if stats_dirty {
                    Some(ServerStatsPersist {
                        unreads: st.server_unreads.clone(),
                        online: st.server_online.clone(),
                    })
                } else {
                    None
                };
                (!was_online, snap)
            };

            if let Some(stats) = persist_stats {
                save_server_stats(client.data_dir(), &stats);
            }
            if became_online {
                client.emit_notif(DiscordNotification::ConnectionChanged(true));
                client.emit_notif(DiscordNotification::AuthStatusChanged { toast: None });
            }
            client.emit_notif(DiscordNotification::VoiceSettingsChanged {
                mute_changed: false,
                deaf_changed: false,
                mode_changed: false,
            });
            client.emit_notif(DiscordNotification::VoiceChannelChanged);
            client.emit_notif(DiscordNotification::ParticipantsChanged);
            client.emit_notif(DiscordNotification::ListsChanged);
            client.emit_notif(DiscordNotification::ServerStatsChanged);
        }

        "voice_settings" => {
            let (mute_changed, deaf_changed, mode_changed) = {
                let mut st = client.state.write().unwrap();
                let prev_m = st.mute;
                let prev_d = st.deaf;
                let prev_mode = st.input_mode.clone();
                if let Some(m) = msg.get("mute").and_then(|x| x.as_bool()) {
                    st.mute = m;
                }
                if let Some(d) = msg.get("deaf").and_then(|x| x.as_bool()) {
                    st.deaf = d;
                }
                if let Some(im) = msg.get("input_mode").and_then(|x| x.as_str()) {
                    st.input_mode = im.to_string();
                }
                if let Some(iv) = msg.get("input_volume").and_then(|x| x.as_f64()) {
                    st.input_volume = iv.clamp(0.0, 100.0);
                }
                if let Some(ov) = msg.get("output_volume").and_then(|x| x.as_f64()) {
                    st.output_volume = ov.clamp(0.0, 200.0);
                }
                (
                    st.mute != prev_m,
                    st.deaf != prev_d,
                    st.input_mode != prev_mode,
                )
            };
            client.emit_notif(DiscordNotification::VoiceSettingsChanged {
                mute_changed,
                deaf_changed,
                mode_changed,
            });
        }

        "voice_channel" => {
            {
                let mut st = client.state.write().unwrap();
                st.active_voice_channel_id = msg
                    .get("channel_id")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                st.active_voice_guild_id = msg
                    .get("guild_id")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                st.active_voice_channel_name = msg
                    .get("channel_name")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                st.participants = msg
                    .get("participants")
                    .and_then(|x| x.as_array())
                    .map(|a| parse_bridge_participants(a))
                    .unwrap_or_default();
                if let Some(sp) = msg.get("speaking_users").and_then(|x| x.as_array()) {
                    st.speaking_users = sp
                        .iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect();
                } else if st.active_voice_channel_id.is_none() {
                    st.speaking_users.clear();
                }
            }
            client.emit_notif(DiscordNotification::VoiceChannelChanged);
            client.emit_notif(DiscordNotification::ParticipantsChanged);
        }

        "speaking" => {
            if let Some(uid) = msg.get("user_id").and_then(|x| x.as_str()) {
                let speaking = msg
                    .get("speaking")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false);
                let changed = {
                    let mut st = client.state.write().unwrap();
                    if speaking {
                        st.speaking_users.insert(uid.to_string())
                    } else {
                        st.speaking_users.remove(uid)
                    }
                };
                if changed {
                    client.emit_notif(DiscordNotification::SpeakingChanged);
                }
            }
        }

        "guilds" => {
            if let Some(arr) = msg.get("guilds").and_then(|x| x.as_array()) {
                {
                    let mut st = client.state.write().unwrap();
                    st.guilds = parse_bridge_guilds(arr);
                }
                client.emit_notif(DiscordNotification::ListsChanged);
            }
        }

        "channels" => {
            if let (Some(gid), Some(arr)) = (
                msg.get("guild_id").and_then(|x| x.as_str()),
                msg.get("channels").and_then(|x| x.as_array()),
            ) {
                {
                    let mut st = client.state.write().unwrap();
                    st.guild_channels
                        .insert(gid.to_string(), parse_bridge_channels(arr));
                }
                client.emit_notif(DiscordNotification::ListsChanged);
            }
        }

        "sounds" => {
            if let (Some(gid), Some(arr)) = (
                msg.get("guild_id").and_then(|x| x.as_str()),
                msg.get("sounds").and_then(|x| x.as_array()),
            ) {
                {
                    let mut st = client.state.write().unwrap();
                    st.soundboard_rpc_unsupported = false;
                    st.guild_sounds
                        .insert(gid.to_string(), parse_bridge_sounds(arr));
                }
                client.emit_notif(DiscordNotification::ListsChanged);
            }
        }

        "notification" => {
            let author_id = msg
                .get("author_id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            if !author_id.is_empty() {
                let channel_id = msg
                    .get("channel_id")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                let username = msg
                    .get("username")
                    .and_then(|x| x.as_str())
                    .unwrap_or("User")
                    .to_string();
                let avatar_hash = msg
                    .get("avatar_hash")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                let icon_url = msg
                    .get("icon_url")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());

                let snapshot = {
                    let mut st = client.state.write().unwrap();
                    if let Some(existing) = st
                        .unread_notifications
                        .iter_mut()
                        .find(|n| n.author_id == author_id)
                    {
                        existing.count = existing.count.saturating_add(1);
                        if channel_id.is_some() {
                            existing.channel_id = channel_id;
                        }
                    } else {
                        st.unread_notifications.insert(
                            0,
                            UnreadNotification {
                                author_id,
                                channel_id,
                                username,
                                avatar_hash,
                                icon_url,
                                count: 1,
                            },
                        );
                        st.unread_notifications.truncate(25);
                    }
                    st.unread_notifications.clone()
                };
                save_unread_notifications(client.data_dir(), &snapshot);
                client.emit_notif(DiscordNotification::NotificationReceived);
            }
        }

        "server_stats" => {
            if let Some(gid) = msg.get("guild_id").and_then(|x| x.as_str()) {
                let persist = {
                    let mut st = client.state.write().unwrap();
                    if let Some(u) = msg.get("unreads").and_then(|x| x.as_u64()) {
                        st.server_unreads.insert(gid.to_string(), u as u32);
                    }
                    if let Some(o) = msg.get("online").and_then(|x| x.as_u64()) {
                        st.server_online.insert(gid.to_string(), o as u32);
                    }
                    ServerStatsPersist {
                        unreads: st.server_unreads.clone(),
                        online: st.server_online.clone(),
                    }
                };
                save_server_stats(client.data_dir(), &persist);
                client.emit_notif(DiscordNotification::ServerStatsChanged);
            }
        }

        "soundboard_result" => {
            let slot = msg
                .get("slot")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let ok = msg.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
            let label = msg
                .get("label")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            client.emit_notif(DiscordNotification::SoundboardFeedback { slot, ok, label });
        }

        "bridge_log" => {
            let lvl = msg
                .get("level")
                .and_then(|x| x.as_str())
                .unwrap_or("info");
            let text = msg
                .get("message")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            if !text.is_empty() {
                eprintln!("[ballista-discord] [bridge:{lvl}] {text}");
            }
        }

        _ => {}
    }
}

fn mark_bridge_disconnected(client: &DiscordClient, status: String) {
    let was_connected = {
        let mut st = client.state.write().unwrap();
        let prev = st.connected || st.authenticated;
        st.connected = false;
        st.authenticated = false;
        st.authorizing = false;
        st.active_voice_channel_id = None;
        st.active_voice_guild_id = None;
        st.participants.clear();
        st.speaking_users.clear();
        st.status_message = status;
        prev
    };
    if was_connected {
        client.emit_notif(DiscordNotification::ConnectionChanged(false));
    }
    client.emit_notif(DiscordNotification::AuthStatusChanged { toast: None });
}

/// Option 1A: Connects to a third-party Electron/Chromium Discord client (Vesktop, Equibop,
/// Legcord, ArmCord) over Chrome DevTools Protocol (`--remote-debugging-port=<port>`).
pub async fn run_cdp_cycle(
    client: &DiscordClient,
    action_rx: &mut mpsc::UnboundedReceiver<IpcAction>,
    cdp_port: u16,
) {
    let list_url = format!("http://127.0.0.1:{cdp_port}/json/list");
    let targets_body = match client.http_client().get(&list_url).send().await {
        Ok(resp) if resp.status().is_success() => match resp.text().await {
            Ok(txt) => txt,
            Err(_) => {
                mark_bridge_disconnected(
                    client,
                    format!(
                        "Waiting for Vesktop/Electron DevTools on 127.0.0.1:{cdp_port} (launch with --remote-debugging-port={cdp_port})…"
                    ),
                );
                return;
            }
        },
        _ => {
            mark_bridge_disconnected(
                client,
                format!(
                    "Waiting for Vesktop/Electron DevTools on 127.0.0.1:{cdp_port} (launch with --remote-debugging-port={cdp_port})…"
                ),
            );
            return;
        }
    };

    let Some(ws_url) = select_discord_cdp_target(&targets_body) else {
        mark_bridge_disconnected(
            client,
            format!(
                "DevTools found on port {cdp_port}, waiting for Discord tab to finish loading…"
            ),
        );
        return;
    };

    let (ws_stream, _) = match tokio_tungstenite::connect_async(&ws_url).await {
        Ok(pair) => pair,
        Err(e) => {
            mark_bridge_disconnected(client, format!("CDP connect error on port {cdp_port}: {e}"));
            return;
        }
    };

    let (mut ws_tx, mut ws_rx) = ws_stream.split();
    let mut next_id: u64 = 1;
    let mut send_cdp = |method: &str, params: Value| -> (u64, String) {
        let id = next_id;
        next_id += 1;
        let payload = json!({ "id": id, "method": method, "params": params }).to_string();
        (id, payload)
    };

    // Enable Runtime, register binding, and inject our universal bridge script
    for (method, params) in [
        ("Runtime.enable", json!({})),
        (
            "Runtime.addBinding",
            json!({ "name": "__ballistaDiscordEmit" }),
        ),
        (
            "Runtime.evaluate",
            json!({
                "expression": BALLISTA_CDP_BRIDGE_JS,
                "returnByValue": false,
                "awaitPromise": false,
            }),
        ),
    ] {
        let (_, msg) = send_cdp(method, params);
        if ws_tx.send(WsMessage::Text(msg.into())).await.is_err() {
            mark_bridge_disconnected(client, "CDP stream closed during bridge setup.".into());
            return;
        }
    }

    let mut heartbeat = tokio::time::interval(Duration::from_secs(12));
    heartbeat.tick().await;

    loop {
        tokio::select! {
            _ = client.wake_notified() => {
                if client.config_snapshot().client_mode != ClientMode::ThirdPartyCdp
                    || client.config_snapshot().cdp_port != cdp_port
                {
                    break;
                }
            }
            maybe_act = action_rx.recv() => {
                match maybe_act {
                    Some(IpcAction::Reconnect) => break,
                    Some(act) => {
                        if let Some(cmd_val) = ipc_action_to_bridge_cmd(&act) {
                            if let Ok(encoded) = serde_json::to_string(&cmd_val) {
                                let expr = format!(
                                    "window.__ballistaDiscordCmd && window.__ballistaDiscordCmd({encoded});"
                                );
                                let (_, msg) = send_cdp(
                                    "Runtime.evaluate",
                                    json!({ "expression": expr, "awaitPromise": false }),
                                );
                                if ws_tx.send(WsMessage::Text(msg.into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    None => return,
                }
            }
            _ = heartbeat.tick() => {
                // Re-inject silently if Discord Web reloaded/navigated
                let expr = format!(
                    "if (typeof window.__ballistaDiscordCmd !== 'function') {{ {BALLISTA_CDP_BRIDGE_JS} }}"
                );
                let (_, msg) = send_cdp(
                    "Runtime.evaluate",
                    json!({ "expression": expr, "awaitPromise": false }),
                );
                if ws_tx.send(WsMessage::Text(msg.into())).await.is_err() {
                    break;
                }
            }
            ws_item = ws_rx.next() => {
                match ws_item {
                    Some(Ok(WsMessage::Text(txt))) => {
                        if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                            if let Some(exc) = v
                                .get("result")
                                .and_then(|r| r.get("exceptionDetails"))
                            {
                                eprintln!("[ballista-discord] [cdp-eval-error] {exc}");
                            }
                            if v.get("method").and_then(|m| m.as_str()) == Some("Runtime.bindingCalled") {
                                let name = v
                                    .get("params")
                                    .and_then(|p| p.get("name"))
                                    .and_then(|n| n.as_str());
                                if name == Some("__ballistaDiscordEmit") {
                                    if let Some(payload_str) = v
                                        .get("params")
                                        .and_then(|p| p.get("payload"))
                                        .and_then(|x| x.as_str())
                                    {
                                        if let Ok(bridge_msg) = serde_json::from_str::<Value>(payload_str) {
                                            apply_bridge_message(client, &bridge_msg, "Vesktop (CDP)");
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Some(Ok(WsMessage::Ping(p))) => {
                        let _ = ws_tx.send(WsMessage::Pong(p)).await;
                    }
                    Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                    _ => {}
                }
            }
        }
    }

    mark_bridge_disconnected(
        client,
        format!("Disconnected from DevTools bridge (port {cdp_port}) · Reconnecting…"),
    );
}

/// Option 1B: Runs a localhost-only WebSocket server (`127.0.0.1:<ws_port>`) that accepts
/// connections from the official `BallistaRPC` Vencord / Equicord companion plugin.
pub async fn run_ws_plugin_server(
    client: &DiscordClient,
    action_rx: &mut mpsc::UnboundedReceiver<IpcAction>,
    ws_port: u16,
) {
    let addr: SocketAddr = ([127, 0, 0, 1], ws_port).into();
    let listener = match TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            mark_bridge_disconnected(
                client,
                format!("Failed to bind BallistaRPC WebSocket on 127.0.0.1:{ws_port}: {e}"),
            );
            return;
        }
    };

    mark_bridge_disconnected(
        client,
        format!("Listening on ws://127.0.0.1:{ws_port} · Waiting for BallistaRPC plugin…"),
    );

    loop {
        let cfg = client.config_snapshot();
        if cfg.client_mode != ClientMode::ThirdPartyPlugin || cfg.ws_bridge_port != ws_port {
            return;
        }

        // Wait for an incoming companion plugin connection (while honoring reconnect / mode changes)
        let stream = tokio::select! {
            _ = client.wake_notified() => continue,
            maybe_act = action_rx.recv() => {
                match maybe_act {
                    Some(IpcAction::Reconnect) => return,
                    None => return,
                    _ => continue,
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((s, _peer)) => s,
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        continue;
                    }
                }
            }
        };

        let ws_stream = match tokio_tungstenite::accept_async(stream).await {
            Ok(ws) => ws,
            Err(_) => continue,
        };

        let (mut ws_tx, mut ws_rx) = ws_stream.split();
        let required_token = client.config_snapshot().ws_bridge_token.trim().to_string();
        let mut authed = required_token.is_empty();

        // Ask the freshly connected plugin for an immediate state snapshot if no auth token is required
        if authed {
            let _ = ws_tx
                .send(WsMessage::Text(json!({ "type": "refresh_all" }).to_string().into()))
                .await;
        }

        loop {
            tokio::select! {
                _ = client.wake_notified() => {
                    let cur = client.config_snapshot();
                    if cur.client_mode != ClientMode::ThirdPartyPlugin || cur.ws_bridge_port != ws_port {
                        return;
                    }
                }
                maybe_act = action_rx.recv() => {
                    match maybe_act {
                        Some(IpcAction::Reconnect) => return,
                        Some(act) => {
                            if authed {
                                if let Some(cmd_val) = ipc_action_to_bridge_cmd(&act) {
                                    if ws_tx.send(WsMessage::Text(cmd_val.to_string().into())).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                        None => return,
                    }
                }
                ws_item = ws_rx.next() => {
                    match ws_item {
                        Some(Ok(WsMessage::Text(txt))) => {
                            if let Ok(msg) = serde_json::from_str::<Value>(&txt) {
                                if !authed {
                                    let got = msg
                                        .get("token")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    if got == required_token {
                                        authed = true;
                                        let _ = ws_tx
                                            .send(WsMessage::Text(
                                                json!({ "type": "refresh_all" }).to_string().into(),
                                            ))
                                            .await;
                                    } else {
                                        let _ = ws_tx
                                            .send(WsMessage::Text(
                                                json!({ "type": "error", "message": "Invalid auth token" })
                                                    .to_string()
                                                    .into(),
                                            ))
                                            .await;
                                        break;
                                    }
                                }
                                apply_bridge_message(client, &msg, "BallistaRPC Plugin");
                            }
                        }
                        Some(Ok(WsMessage::Ping(p))) => {
                            let _ = ws_tx.send(WsMessage::Pong(p)).await;
                        }
                        Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                        _ => {}
                    }
                }
            }
        }

        mark_bridge_disconnected(
            client,
            format!("BallistaRPC plugin disconnected · Listening on ws://127.0.0.1:{ws_port}…"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discord_ipc::{DiscordConfig, PendingKind};
    use std::path::PathBuf;

    #[test]
    fn selects_discord_cdp_target_from_vesktop_and_electron_lists() {
        let vesktop_list = r#"[
            {"type":"background_page","title":"DevTools","url":"devtools://devtools","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/BG"},
            {"type":"page","title":"Discord | #general","url":"https://discord.com/channels/123/456","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/MAIN"}
        ]"#;
        assert_eq!(
            select_discord_cdp_target(vesktop_list).as_deref(),
            Some("ws://127.0.0.1:9222/devtools/page/MAIN")
        );

        let fallback_list = r#"[
            {"type":"page","title":"Vesktop","url":"file:///app/index.html","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/VK"}
        ]"#;
        assert_eq!(
            select_discord_cdp_target(fallback_list).as_deref(),
            Some("ws://127.0.0.1:9222/devtools/page/VK")
        );
    }

    #[test]
    fn converts_ipc_actions_to_unified_bridge_commands() {
        let mute_cmd = ipc_action_to_bridge_cmd(&IpcAction::SendRaw {
            cmd: "SET_VOICE_SETTINGS".into(),
            args: Some(json!({ "mute": true })),
            evt: None,
            kind: PendingKind::Ignore,
        })
        .unwrap();
        assert_eq!(mute_cmd, json!({ "type": "set_voice_mute", "mute": true }));

        let vc_cmd = ipc_action_to_bridge_cmd(&IpcAction::SendRaw {
            cmd: "SELECT_VOICE_CHANNEL".into(),
            args: Some(json!({ "channel_id": "999", "force": true })),
            evt: None,
            kind: PendingKind::Ignore,
        })
        .unwrap();
        assert_eq!(
            vc_cmd,
            json!({ "type": "select_voice_channel", "channel_id": "999" })
        );

        let sb_cmd = ipc_action_to_bridge_cmd(&IpcAction::PlaySoundboard {
            slot: "key_0".into(),
            sound_id: "42".into(),
            guild_id: "100".into(),
        })
        .unwrap();
        assert_eq!(
            sb_cmd,
            json!({ "type": "play_soundboard", "slot": "key_0", "sound_id": "42", "guild_id": "100" })
        );
    }

    #[tokio::test]
    async fn unified_bridge_snapshot_and_incremental_events_hydrate_discord_state() {
        let tmp = std::env::temp_dir().join(format!("ballista_discord_test_{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&tmp);
        let (ntx, mut nrx) = mpsc::unbounded_channel();
        let cfg = DiscordConfig {
            client_mode: ClientMode::ThirdPartyPlugin,
            ..Default::default()
        };
        let client = DiscordClient::start(cfg, tmp.clone(), tmp.clone(), ntx);

        apply_bridge_message(
            &client,
            &json!({
                "type": "state_snapshot",
                "client": "Vesktop (CDP)",
                "user": { "id": "1", "username": "oscar", "global_name": "Oscar", "avatar": null },
                "voice": { "mute": true, "deaf": false, "input_mode": "VOICE_ACTIVITY", "input_volume": 85.0, "output_volume": 120.0 },
                "guilds": [{ "id": "g1", "name": "Ballista HQ", "icon_url": null }],
                "active_voice": {
                    "channel_id": "vc1",
                    "guild_id": "g1",
                    "channel_name": "Lounge",
                    "participants": [{ "user_id": "2", "username": "alex", "display_name": "Alex", "volume": 90, "mute": false }]
                },
                "speaking_users": ["2"]
            }),
            "Vesktop (CDP)",
        );

        {
            let st = client.state.read().unwrap();
            assert!(st.is_online());
            assert_eq!(st.user.display_name(), "Oscar");
            assert!(st.mute);
            assert!(!st.deaf);
            assert_eq!(st.input_volume, 85.0);
            assert_eq!(st.output_volume, 120.0);
            assert_eq!(st.guilds.len(), 1);
            assert_eq!(st.active_voice_channel_id.as_deref(), Some("vc1"));
            assert_eq!(st.participants.len(), 1);
            assert!(st.speaking_users.contains("2"));
        }

        // Incremental speaking stop + unmute
        apply_bridge_message(
            &client,
            &json!({ "type": "speaking", "user_id": "2", "speaking": false }),
            "Vesktop (CDP)",
        );
        apply_bridge_message(
            &client,
            &json!({ "type": "voice_settings", "mute": false, "deaf": true }),
            "Vesktop (CDP)",
        );
        {
            let st = client.state.read().unwrap();
            assert!(!st.mute);
            assert!(st.deaf);
            assert!(!st.speaking_users.contains("2"));
        }

        // Drain notifications to verify events fired
        assert!(nrx.try_recv().is_ok());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn ws_plugin_server_accepts_companion_connection_and_exchanges_messages() {
        let tmp = PathBuf::from(std::env::temp_dir())
            .join(format!("ballista_discord_ws_{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&tmp);

        // Pick an ephemeral free localhost port
        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let (ntx, _nrx) = mpsc::unbounded_channel();
        let cfg = DiscordConfig {
            client_mode: ClientMode::ThirdPartyPlugin,
            ws_bridge_port: port,
            ws_bridge_token: "secret123".into(),
            ..Default::default()
        };
        let client = DiscordClient::start(cfg, tmp.clone(), tmp.clone(), ntx);

        // Connect as a simulated BallistaRPC Vencord plugin
        let ws_url = format!("ws://127.0.0.1:{port}");
        let mut connected = None;
        for _ in 0..20 {
            if let Ok((ws, _)) = tokio_tungstenite::connect_async(&ws_url).await {
                connected = Some(ws);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let ws = connected.expect("BallistaRPC server should accept loopback WS");
        let (mut tx, mut rx) = ws.split();

        // Send authenticated hello + snapshot
        tx.send(WsMessage::Text(
            json!({
                "type": "state_snapshot",
                "token": "secret123",
                "client": "BallistaRPC (Vencord)",
                "user": { "id": "77", "username": "tombstone", "global_name": "Tombstone2U" },
                "voice": { "mute": false, "deaf": false }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

        // Server should reply with refresh_all, then forward mute command
        let first = tokio::time::timeout(Duration::from_secs(2), rx.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let first_v: Value = serde_json::from_str(&first.into_text().unwrap()).unwrap();
        assert_eq!(first_v["type"], "refresh_all");

        client.set_voice_mute(true);
        let second = tokio::time::timeout(Duration::from_secs(2), rx.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let second_v: Value = serde_json::from_str(&second.into_text().unwrap()).unwrap();
        assert_eq!(second_v, json!({ "type": "set_voice_mute", "mute": true }));

        assert!(client.state.read().unwrap().is_online());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
