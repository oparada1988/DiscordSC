mod discord_ipc;
mod draw;
mod icons;
mod protocol;
mod render;
mod third_party_bridge;
mod uinput_hotkey;

use discord_ipc::{
    load_config, save_config, CallParticipant, ClientMode, DiscordClient, DiscordNotification,
    DiscordState,
};
use draw::write_png_atomic;
use protocol::{
    BridgeActionMeta, BridgeActionStateMeta, BridgeCommand, BridgeConfigRow, BridgeEvent,
    HostEmitter,
};
use render::{
    generate_store_assets, render_animated_or_static_key, render_call_mixer_dial,
    render_call_mixer_key, render_deafen_dial, render_mute_dial, render_notification_key,
    render_server_status_key, render_soundboard_key, render_voice_channel_dial, AnimClip,
    AnimKind, AssetBank, ClipPlayback, OneShotEffect, DISCORD_BLURPLE, DISCORD_GREEN, DISCORD_RED,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tiny_skia::Pixmap;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, Mutex, Notify};

const PLUGIN_ID: &str = "com_oparada_BallistaDiscord";
const PLUGIN_NAME: &str = "Discord";
const HOLD_THRESHOLD_SECS: f32 = 0.55;
const STEP_OPTIONS: &[&str] = &["2%", "5%", "10%", "15%", "20%"];

fn action_stem(action_id: &str) -> &str {
    action_id.rsplit("::").next().unwrap_or(action_id)
}

fn is_dial_slot(slot: &str) -> bool {
    slot.contains("::dial_") || slot.contains("::touch_") || slot.starts_with("dial_")
}

fn open_discord_uri(uri: &str) {
    let _ = Command::new("xdg-open")
        .arg(uri)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

#[derive(Clone)]
struct SlotInstance {
    action_id: String,
    settings: HashMap<String, Value>,
    /// Active bespoke one-shot GIF clip (strictly non-looping, clears to None -> 0 FPS idle!)
    clip: Option<ClipPlayback>,
    /// Lightweight fallback one-shot effect (dials & custom emoji/server icons; clears to None -> 0 FPS idle!)
    effect: Option<OneShotEffect>,
    /// Active press start instant (used ONLY while user physically holds Notification or CallMixer dial)
    key_down_at: Option<Instant>,
    hold_triggered: bool,
    /// PTT local talking visual flag
    ptt_talking: bool,
    /// Notification avatar cycle cursor
    notif_cursor: usize,
    /// Call mixer selected participant index & pinned user_id
    mixer_cursor: usize,
    mixer_pinned_uid: Option<String>,
    /// Voice channel dial carousel cursor
    voice_dial_cursor: usize,
    /// Smoothly interpolated dial volume (snaps and stops animating within ~150ms)
    display_vol: f32,
    vol_initialized: bool,
    /// Optional short-lived status feedback (e.g. "Cleared", "Join Voice First")
    transient_label: Option<String>,
    transient_until: Option<Instant>,
    /// Tracks resting preview emission & 2-state index
    resting_sent: bool,
    last_emitted_state: Option<usize>,
    last_top_label: Option<String>,
    last_bottom_label: Option<String>,
    last_static_sig: String,
}

impl SlotInstance {
    fn new(action_id: String, settings: HashMap<String, Value>) -> Self {
        Self {
            action_id,
            settings,
            clip: None,
            effect: None,
            key_down_at: None,
            hold_triggered: false,
            ptt_talking: false,
            notif_cursor: 0,
            mixer_cursor: 0,
            mixer_pinned_uid: None,
            voice_dial_cursor: 0,
            display_vol: 100.0,
            vol_initialized: false,
            transient_label: None,
            transient_until: None,
            resting_sent: false,
            last_emitted_state: None,
            last_top_label: None,
            last_bottom_label: None,
            last_static_sig: String::new(),
        }
    }

    fn get_str(&self, key: &str, default: &str) -> String {
        self.settings
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or(default)
            .to_string()
    }

    fn get_bool(&self, key: &str, default: bool) -> bool {
        self.settings
            .get(key)
            .and_then(|v| v.as_bool().or_else(|| v.as_str().map(|s| s == "true")))
            .unwrap_or(default)
    }

    fn step_size(&self) -> i32 {
        let raw = self.get_str("step_size", "5%");
        raw.trim().trim_end_matches('%').parse::<i32>().unwrap_or(5).clamp(1, 50)
    }

    fn hold_progress(&self) -> f32 {
        match self.key_down_at {
            Some(t) if !self.hold_triggered => {
                (t.elapsed().as_secs_f32() / HOLD_THRESHOLD_SECS).clamp(0.0, 1.0)
            }
            _ => 0.0,
        }
    }

    /// Starts a strictly one-shot animated GIF clip.
    /// If the exact same clip is already playing (e.g. Discord IPC echoed back a local keypress),
    /// keeps the running playback smooth without restarting from frame 0.
    fn trigger_clip(&mut self, next: ClipPlayback) {
        if let Some(ref cur) = self.clip {
            if cur.clip == next.clip && cur.frames == next.frames {
                return;
            }
        }
        self.clip = Some(next);
    }

    fn trigger_effect(&mut self, kind: AnimKind, accent: [u8; 4]) {
        self.effect = Some(OneShotEffect::new(kind, accent));
    }

    fn set_transient_label(&mut self, text: impl Into<String>, secs: f32) {
        self.transient_label = Some(text.into());
        self.transient_until = Some(Instant::now() + Duration::from_secs_f32(secs));
    }

    fn active_transient_label(&self) -> Option<&str> {
        if let Some(until) = self.transient_until {
            if Instant::now() < until {
                return self.transient_label.as_deref();
            }
        }
        None
    }

    /// Returns true ONLY while an event-driven one-shot clip/effect, physical hold, or dial lerp is active.
    /// When idle, this is strictly `false` (0 FPS / 0 CPU).
    fn is_animating(&self, target_vol: Option<f32>) -> bool {
        if self.clip.is_some() {
            return true;
        }
        if self.effect.as_ref().is_some_and(|e| e.remaining > 0.001) {
            return true;
        }
        if self.key_down_at.is_some() && !self.hold_triggered {
            return true;
        }
        if let Some(until) = self.transient_until {
            if Instant::now() < until {
                return true;
            }
        }
        if let Some(tv) = target_vol {
            if self.vol_initialized && (self.display_vol - tv).abs() > 0.25 {
                return true;
            }
        }
        false
    }
}

struct PluginState {
    plugin_dir: Option<PathBuf>,
    data_dir: PathBuf,
    cache_dir: PathBuf,
    assets: AssetBank,
    discord: DiscordClient,
    slots: HashMap<String, SlotInstance>,
    anim_notify: Arc<Notify>,
}

impl PluginState {
    fn wake_animator(&mut self) {
        if self.has_any_animating_slot() {
            self.anim_notify.notify_one();
        }
    }
    fn build_action_metas() -> Vec<BridgeActionMeta> {
        // Strictly monochrome Freedesktop symbolic icons in Ballista's Actions sidebar
        // (adapts automatically to Midnight Dark, System Dark, and System Light themes).
        let specs: &[(&str, &str, &str, bool, bool, &[&str])] = &[
            ("MuteAction", "Discord Mute", "audio-input-microphone-symbolic", true, true, &["Unmuted", "Muted"]),
            ("DeafenAction", "Discord Deafen", "audio-headphones-symbolic", true, true, &["Undeafened", "Deafened"]),
            ("PushToTalkAction", "Push to Talk", "microphone-sensitivity-high-symbolic", true, false, &["Idle", "Talking"]),
            ("InputModeAction", "Discord Input Mode", "audio-card-symbolic", true, false, &["Voice Activity", "Push to Talk"]),
            ("VideoAction", "Discord Camera", "camera-web-symbolic", true, false, &["Camera Off", "Camera On"]),
            ("ScreenShareAction", "Screen Share", "video-display-symbolic", true, false, &["Idle", "Live"]),
            ("SoundboardAction", "Soundboard Sound", "folder-music-symbolic", true, false, &[]),
            ("VoiceChannelAction", "Voice Channel Switch", "call-start-symbolic", true, true, &["Idle", "Connected"]),
            ("TextChannelAction", "Text Channel Switch", "chat-message-new-symbolic", true, false, &[]),
            ("ServerStatusAction", "Server Status", "network-server-symbolic", true, false, &[]),
            ("NotificationAction", "Discord Notifications", "alarm-symbolic", true, false, &[]),
            ("CallMixerAction", "Discord Call Mixer", "audio-headset-symbolic", true, true, &[]),
        ];

        specs
            .iter()
            .map(|(stem, name, sym, key, dial, state_labels)| BridgeActionMeta {
                action_id: format!("{PLUGIN_ID}::{stem}"),
                action_name: (*name).to_string(),
                icon_path: String::new(),
                icon_name: (*sym).to_string(),
                supports_key: *key,
                supports_dial: *dial,
                supports_touchscreen: *dial,
                states: state_labels
                    .iter()
                    .map(|lbl| BridgeActionStateMeta {
                        label: (*lbl).to_string(),
                        default_icon: String::new(),
                    })
                    .collect(),
            })
            .collect()
    }

    fn selector_icon_path(&self) -> String {
        let p = self.assets.asset_path("discord-symbolic.svg");
        if p.is_file() {
            p.to_string_lossy().to_string()
        } else {
            String::new()
        }
    }

    fn build_plugin_settings_rows(&self) -> Vec<BridgeConfigRow> {
        let cfg = self.discord.config_snapshot();
        let st = self.discord.state.read().unwrap().clone();
        let is_official = cfg.client_mode == ClientMode::OfficialIpc;
        let is_cdp = cfg.client_mode == ClientMode::ThirdPartyCdp;
        let is_plugin = cfg.client_mode == ClientMode::ThirdPartyPlugin;
        let mut rows = Vec::new();

        // 0: Client Mode selector
        let mut r0 = BridgeConfigRow::new(0, "ComboRow", "Discord Client Mode");
        r0.subtitle = "Choose Official Discord IPC, Vesktop/Equibop/Legcord DevTools bridge, or BallistaRPC Vencord/Equicord plugin".into();
        r0.options = vec![
            "Official Discord (Local IPC)".into(),
            "Vesktop / Third-Party (DevTools Bridge)".into(),
            "Vencord / Equicord Plugin (BallistaRPC)".into(),
        ];
        r0.selected = cfg.client_mode.as_index();
        rows.push(r0);

        // 1: Client ID (Official IPC)
        let mut r1 = BridgeConfigRow::new(1, "EntryRow", "Client ID");
        r1.subtitle = "From Discord Developer Portal → Application → General Information".into();
        r1.text = cfg.client_id.clone();
        r1.visible = is_official;
        rows.push(r1);

        // 2: Client Secret (Official IPC)
        let mut r2 = BridgeConfigRow::new(2, "PasswordRow", "Client Secret");
        r2.subtitle = "From Discord Developer Portal → OAuth2 → Client Secret".into();
        r2.text = cfg.client_secret.clone();
        r2.visible = is_official;
        rows.push(r2);

        // 3: Redirect URI (Official IPC)
        let mut r3 = BridgeConfigRow::new(3, "EntryRow", "Redirect URI");
        r3.subtitle = "Must match OAuth2 Redirects in your Discord application (default http://localhost:9000)".into();
        r3.text = cfg.redirect_uri.clone();
        r3.visible = is_official;
        rows.push(r3);

        // 4: Save & Reconnect button (Official IPC)
        let mut r4 = BridgeConfigRow::new(4, "ButtonRow", "Save Credentials");
        r4.subtitle = "Persist client credentials and reconnect to local Discord IPC".into();
        r4.button_label = "Save & Reconnect".into();
        r4.visible = is_official;
        rows.push(r4);

        // 5: Authorize / Re-Authorize button (Official IPC)
        let mut r5 = BridgeConfigRow::new(5, "ButtonRow", "Authorize with Discord");
        r5.subtitle = "Prompt Discord desktop app to grant local voice, channel, soundboard & notification access".into();
        r5.button_label = if st.authorizing {
            "Authorizing…".into()
        } else if !cfg.access_token.is_empty() || st.authenticated {
            "Re-Authorize".into()
        } else {
            "Authorize".into()
        };
        r5.sensitive = !st.authorizing;
        r5.suggested = true;
        r5.visible = is_official;
        rows.push(r5);

        // 6: DevTools Port (Option 1A — CDP)
        let mut r6 = BridgeConfigRow::new(6, "SpinRow", "DevTools Port");
        r6.subtitle = "Localhost port passed to --remote-debugging-port (default 9222)".into();
        r6.min = 1024.0;
        r6.max = 65535.0;
        r6.step = 1.0;
        r6.value = cfg.cdp_port as f64;
        r6.visible = is_cdp;
        rows.push(r6);

        // 7: Reconnect CDP button (Option 1A)
        let mut r7 = BridgeConfigRow::new(7, "ButtonRow", "DevTools Bridge");
        r7.subtitle = "Connect to running Vesktop / Equibop / Legcord / ArmCord client (no Discord OAuth needed)".into();
        r7.button_label = "Connect Now".into();
        r7.suggested = true;
        r7.visible = is_cdp;
        rows.push(r7);

        // 8: CDP Setup Hint (Option 1A)
        let mut r8 = BridgeConfigRow::new(8, "ActionRow", "Launch Flag Required");
        r8.subtitle = format!(
            "Launch your client with: --remote-debugging-port={} (e.g. vesktop --remote-debugging-port={})",
            cfg.cdp_port, cfg.cdp_port
        );
        r8.visible = is_cdp;
        rows.push(r8);

        // 9: WebSocket Bridge Port (Option 1B — BallistaRPC Plugin)
        let mut r9 = BridgeConfigRow::new(9, "SpinRow", "WebSocket Bridge Port");
        r9.subtitle = "Localhost 127.0.0.1 port for the BallistaRPC Vencord/Equicord plugin (default 6469)".into();
        r9.min = 1024.0;
        r9.max = 65535.0;
        r9.step = 1.0;
        r9.value = cfg.ws_bridge_port as f64;
        r9.visible = is_plugin;
        rows.push(r9);

        // 10: Optional Shared Auth Token (Option 1B)
        let mut r10 = BridgeConfigRow::new(10, "PasswordRow", "Auth Token (Optional)");
        r10.subtitle = "Optional shared secret matched in BallistaRPC plugin settings (leave blank for loopback-only)".into();
        r10.text = cfg.ws_bridge_token.clone();
        r10.visible = is_plugin;
        rows.push(r10);

        // 11: Restart WebSocket Bridge button (Option 1B)
        let mut r11 = BridgeConfigRow::new(11, "ButtonRow", "Apply Bridge Settings");
        r11.subtitle = "Restart local WebSocket listener on the configured port & token".into();
        r11.button_label = "Restart Bridge".into();
        r11.suggested = true;
        r11.visible = is_plugin;
        rows.push(r11);

        // 12: BallistaRPC Setup Hint (Option 1B)
        let mut r12 = BridgeConfigRow::new(12, "ActionRow", "Companion Plugin");
        r12.subtitle = format!(
            "Enable the BallistaRPC plugin in Vencord/Equicord and set port {} (no Discord OAuth or launch flags needed)",
            cfg.ws_bridge_port
        );
        r12.visible = is_plugin;
        rows.push(r12);

        // 13: Live Connection Status (always visible)
        let mut r13 = BridgeConfigRow::new(13, "ActionRow", "Connection Status");
        r13.subtitle = if st.is_online() {
            format!(
                "Connected ({}) as {} · {} servers · Mic {} · Deafen {}",
                st.client_label,
                st.user.display_name(),
                st.guilds.len(),
                if st.mute { "Muted" } else { "Live" },
                if st.deaf { "On" } else { "Off" },
            )
        } else {
            st.status_message.clone()
        };
        rows.push(r13);

        rows
    }

    fn build_action_config_rows(&self, slot: &str, inst: &SlotInstance) -> Vec<BridgeConfigRow> {
        let st = self.discord.state.read().unwrap().clone();
        let stem = action_stem(&inst.action_id);
        let is_dial = is_dial_slot(slot);
        let online = st.is_online();
        let mut rows = Vec::new();

        match stem {
            "MuteAction" => {
                if is_dial {
                    let mut r0 = BridgeConfigRow::new(0, "ComboRow", "Volume Step Size");
                    r0.subtitle = "Mic input volume change per dial notch (0–100%)".into();
                    r0.options = STEP_OPTIONS.iter().map(|s| (*s).to_string()).collect();
                    let cur = inst.get_str("step_size", "5%");
                    r0.selected = STEP_OPTIONS.iter().position(|s| *s == cur).unwrap_or(1);
                    rows.push(r0);

                    let mut r1 = BridgeConfigRow::new(1, "ActionRow", "Discord Mic Input Dial");
                    r1.subtitle = "Rotate dial to adjust Discord input volume. Press dial or tap left to toggle mute. Tap bar to jump volume.".into();
                    rows.push(r1);
                } else {
                    let mut r0 = BridgeConfigRow::new(0, "ActionRow", "Discord Mute Action");
                    r0.subtitle = "Toggles Discord microphone mute state with live sync and 2-state custom icon support.".into();
                    rows.push(r0);
                }
            }

            "DeafenAction" => {
                if is_dial {
                    let mut r0 = BridgeConfigRow::new(0, "ComboRow", "Volume Step Size");
                    r0.subtitle = "Voice output volume change per dial notch (0–200%)".into();
                    r0.options = STEP_OPTIONS.iter().map(|s| (*s).to_string()).collect();
                    let cur = inst.get_str("step_size", "5%");
                    r0.selected = STEP_OPTIONS.iter().position(|s| *s == cur).unwrap_or(1);
                    rows.push(r0);

                    let mut r1 = BridgeConfigRow::new(1, "ActionRow", "Discord Output Volume Dial");
                    r1.subtitle = "Rotate dial to adjust Discord voice output volume. Press dial or tap left to toggle deafen. Tap bar to jump volume.".into();
                    rows.push(r1);
                } else {
                    let mut r0 = BridgeConfigRow::new(0, "ActionRow", "Discord Deafen Action");
                    r0.subtitle = "Toggles Discord deafen state (mutes incoming audio and microphone) with 2-state custom icon support.".into();
                    rows.push(r0);
                }
            }

            "PushToTalkAction" => {
                let mut r0 = BridgeConfigRow::new(0, "SwitchRow", "Mute Mic on Connect");
                r0.subtitle = "Automatically mute microphone when Discord connects so it stays muted until held".into();
                r0.active = inst.get_bool("mute_on_connect", true);
                rows.push(r0);

                let mut r1 = BridgeConfigRow::new(1, "ActionRow", "Push to Talk");
                r1.subtitle = "Hold key down to unmute microphone and speak; release key to mute again.".into();
                rows.push(r1);
            }

            "InputModeAction" => {
                let mut r0 = BridgeConfigRow::new(0, "ActionRow", "Discord Input Mode");
                r0.subtitle = "Press key to toggle Discord voice input setting between Voice Activity and Push to Talk.".into();
                rows.push(r0);
            }

            "VideoAction" => {
                let mut r0 = BridgeConfigRow::new(0, "ActionRow", "Discord Camera");
                r0.subtitle = "Press during a voice call for an instant 1-click camera on/off toggle with live sync and 2-state custom icon support.".into();
                rows.push(r0);

                let mut r1 = BridgeConfigRow::new(1, "ActionRow", "Client Compatibility");
                r1.subtitle = "Full native toggle on Vesktop / Equibop / Legcord / ArmCord (DevTools Bridge or BallistaRPC). Official Discord restricts camera RPC writes to partner apps (live status still syncs).".into();
                rows.push(r1);
            }

            "ScreenShareAction" => {
                let mut r0 = BridgeConfigRow::new(0, "ActionRow", "Screen Share");
                r0.subtitle = "Press during a voice call to open the screen/window picker (complete the Wayland/GNOME prompt to go live); press again while live to stop sharing in 1 click. Supports 2-state custom icons.".into();
                rows.push(r0);

                let mut r1 = BridgeConfigRow::new(1, "ActionRow", "Client Compatibility");
                r1.subtitle = "Full native control on Vesktop / Equibop / Legcord / ArmCord (DevTools Bridge or BallistaRPC). Official Discord restricts screen share RPC writes to partner apps — use the Official Discord Hotkey below to bind this key in Discord → Settings → Keybinds.".into();
                rows.push(r1);

                let mut r2 = BridgeConfigRow::new(2, "EntryRow", "Official Discord Hotkey");
                r2.text = inst.get_str("hotkey", "Ctrl+Alt+Shift+F9");
                r2.subtitle = "In Official Discord mode, pressing this key emits this hotkey via Linux uinput. Open Discord → Settings → Keybinds → Add a Keybind, click Record Keybind, and press this Stream Deck key to bind it. Leave empty to use RPC.".into();
                rows.push(r2);
            }

            "SoundboardAction" => {
                let (guild_opts, guild_sel) = build_guild_dropdown(&st, &inst.get_str("guild_id", ""), &inst.get_str("guild_name", ""), "Select a Server...");
                let mut r0 = BridgeConfigRow::new(0, "ComboRow", "Server");
                r0.options = guild_opts;
                r0.selected = guild_sel;
                r0.sensitive = online;
                rows.push(r0);

                let gid = inst.get_str("guild_id", "");
                let saved_sid = inst.get_str("sound_id", "");
                let saved_sname = inst.get_str("sound_name", "");
                let mut r1 = BridgeConfigRow::new(1, "ComboRow", "Sound");
                if !online {
                    r1.options = vec!["Discord disconnected / unauthorized".into()];
                    r1.selected = 0;
                    r1.sensitive = false;
                } else if st.soundboard_rpc_unsupported {
                    r1.options = vec!["Soundboard RPC unsupported".into()];
                    r1.selected = 0;
                    r1.sensitive = false;
                } else if gid.is_empty() {
                    r1.options = vec!["Select a Sound...".into()];
                    r1.selected = 0;
                    r1.sensitive = false;
                } else if let Some(sounds) = st.guild_sounds.get(&gid) {
                    let mut opts = vec!["Select a Sound...".to_string()];
                    let mut sel = 0usize;
                    for (i, s) in sounds.iter().enumerate() {
                        opts.push(s.name.clone());
                        if s.sound_id == saved_sid {
                            sel = i + 1;
                        }
                    }
                    if sel == 0 && !saved_sid.is_empty() && !saved_sname.is_empty() {
                        opts.push(saved_sname);
                        sel = opts.len() - 1;
                    }
                    r1.options = opts;
                    r1.selected = sel;
                    r1.sensitive = true;
                } else {
                    r1.options = vec!["Loading sounds…".into()];
                    r1.selected = 0;
                    r1.sensitive = false;
                }
                rows.push(r1);
            }

            "VoiceChannelAction" => {
                let (guild_opts, guild_sel) = build_guild_dropdown(&st, &inst.get_str("guild_id", ""), &inst.get_str("guild_name", ""), "Select a Server...");
                let mut r0 = BridgeConfigRow::new(0, "ComboRow", "Server");
                r0.options = guild_opts;
                r0.selected = guild_sel;
                r0.sensitive = online;
                rows.push(r0);

                let gid = inst.get_str("guild_id", "");
                let saved_cid = inst.get_str("channel_id", "");
                let saved_cname = inst.get_str("channel_name", "");
                let mut r1 = BridgeConfigRow::new(1, "ComboRow", "Channel");
                if !online {
                    r1.options = vec!["Discord disconnected / unauthorized".into()];
                    r1.selected = 0;
                    r1.sensitive = false;
                } else if gid.is_empty() {
                    r1.options = vec!["Select a Channel...".into()];
                    r1.selected = 0;
                    r1.sensitive = false;
                } else if st.guild_channels.contains_key(&gid) {
                    let chs = st.voice_channels_for_guild(&gid);
                    let mut opts = vec!["Select a Channel...".to_string()];
                    let mut sel = 0usize;
                    for (i, c) in chs.iter().enumerate() {
                        opts.push(c.name.clone());
                        if c.id == saved_cid {
                            sel = i + 1;
                        }
                    }
                    if sel == 0 && !saved_cid.is_empty() && !saved_cname.is_empty() {
                        opts.push(saved_cname);
                        sel = opts.len() - 1;
                    }
                    r1.options = opts;
                    r1.selected = sel;
                    r1.sensitive = true;
                } else {
                    r1.options = vec!["Loading channels…".into()];
                    r1.selected = 0;
                    r1.sensitive = false;
                }
                r1.visible = !is_dial;
                rows.push(r1);

                let mut r2 = BridgeConfigRow::new(2, "SwitchRow", "Display Server Icon");
                r2.subtitle = "Show Discord server icon when not connected to this channel".into();
                r2.active = inst.get_bool("use_server_icon", false);
                r2.visible = !is_dial;
                rows.push(r2);

                if is_dial {
                    let mut r3 = BridgeConfigRow::new(3, "ActionRow", "Voice Channel Carousel Dial");
                    r3.subtitle = "Rotate dial to scroll voice channels in the selected server. Press or tap to join/leave.".into();
                    rows.push(r3);
                }
            }

            "TextChannelAction" => {
                let (guild_opts, guild_sel) = build_guild_dropdown(&st, &inst.get_str("guild_id", ""), &inst.get_str("guild_name", ""), "Select a Server...");
                let mut r0 = BridgeConfigRow::new(0, "ComboRow", "Server");
                r0.options = guild_opts;
                r0.selected = guild_sel;
                r0.sensitive = online;
                rows.push(r0);

                let gid = inst.get_str("guild_id", "");
                let saved_cid = inst.get_str("channel_id", "");
                let saved_cname = inst.get_str("channel_name", "");
                let mut r1 = BridgeConfigRow::new(1, "ComboRow", "Channel");
                if !online {
                    r1.options = vec!["Discord disconnected / unauthorized".into()];
                    r1.selected = 0;
                    r1.sensitive = false;
                } else if gid.is_empty() {
                    r1.options = vec!["Select a Channel...".into()];
                    r1.selected = 0;
                    r1.sensitive = false;
                } else if st.guild_channels.contains_key(&gid) {
                    let chs = st.text_channels_for_guild(&gid);
                    let mut opts = vec!["Select a Channel...".to_string()];
                    let mut sel = 0usize;
                    for (i, c) in chs.iter().enumerate() {
                        opts.push(c.name.clone());
                        if c.id == saved_cid {
                            sel = i + 1;
                        }
                    }
                    if sel == 0 && !saved_cid.is_empty() && !saved_cname.is_empty() {
                        opts.push(saved_cname);
                        sel = opts.len() - 1;
                    }
                    r1.options = opts;
                    r1.selected = sel;
                    r1.sensitive = true;
                } else {
                    r1.options = vec!["Loading channels…".into()];
                    r1.selected = 0;
                    r1.sensitive = false;
                }
                rows.push(r1);

                let mut r2 = BridgeConfigRow::new(2, "SwitchRow", "Display Server Icon");
                r2.subtitle = "Show Discord server icon as key background".into();
                r2.active = inst.get_bool("use_server_icon", false);
                rows.push(r2);
            }

            "ServerStatusAction" => {
                let (guild_opts, guild_sel) = build_guild_dropdown(&st, &inst.get_str("guild_id", ""), &inst.get_str("guild_name", ""), "Select a Server...");
                let mut r0 = BridgeConfigRow::new(0, "ComboRow", "Server");
                r0.options = guild_opts;
                r0.selected = guild_sel;
                r0.sensitive = online;
                rows.push(r0);

                let mut r1 = BridgeConfigRow::new(1, "SwitchRow", "Display Server Icon");
                r1.subtitle = "Show selected server icon behind member count & unread badges".into();
                r1.active = inst.get_bool("use_server_icon", true);
                rows.push(r1);

                let mut r2 = BridgeConfigRow::new(2, "SwitchRow", "Include Unread Channels");
                r2.subtitle = "Count unmuted unread channels in addition to @mentions".into();
                r2.active = inst.get_bool("count_unread_channels", false);
                rows.push(r2);
            }

            "NotificationAction" => {
                let mut r0 = BridgeConfigRow::new(0, "ActionRow", "Discord Notification Hub");
                r0.subtitle = "Displays unread DM/mention counter and cycling sender avatars (5s). Tap to open active DM; hold 0.55s to clear all.".into();
                rows.push(r0);
            }

            "CallMixerAction" => {
                let (guild_opts, guild_sel) = build_guild_dropdown(&st, &inst.get_str("guild_id", ""), &inst.get_str("guild_name", ""), "Current Active Call");
                let mut r0 = BridgeConfigRow::new(0, "ComboRow", "Discord Server");
                r0.subtitle = "Pin a specific server or track whichever active call you join".into();
                r0.options = guild_opts;
                r0.selected = guild_sel;
                r0.sensitive = online;
                rows.push(r0);

                let gid = inst.get_str("guild_id", "");
                let saved_cid = inst.get_str("channel_id", "");
                let saved_cname = inst.get_str("channel_name", "");
                let mut r1 = BridgeConfigRow::new(1, "ComboRow", "Voice Channel");
                r1.subtitle = "Select a specific voice channel or 'Any Voice Channel'".into();
                if !online || gid.is_empty() {
                    r1.options = vec!["Any Voice Channel".into()];
                    r1.selected = 0;
                    r1.sensitive = false;
                } else if st.guild_channels.contains_key(&gid) {
                    let chs = st.voice_channels_for_guild(&gid);
                    let mut opts = vec!["Any Voice Channel".to_string()];
                    let mut sel = 0usize;
                    for (i, c) in chs.iter().enumerate() {
                        opts.push(c.name.clone());
                        if c.id == saved_cid {
                            sel = i + 1;
                        }
                    }
                    if sel == 0 && !saved_cid.is_empty() && !saved_cname.is_empty() {
                        opts.push(saved_cname);
                        sel = opts.len() - 1;
                    }
                    r1.options = opts;
                    r1.selected = sel;
                    r1.sensitive = true;
                } else {
                    r1.options = vec!["Loading channels…".into()];
                    r1.selected = 0;
                    r1.sensitive = false;
                }
                rows.push(r1);

                let mut r2 = BridgeConfigRow::new(2, "ComboRow", "Volume Step Size");
                r2.subtitle = "Volume percentage changed per dial notch".into();
                r2.options = STEP_OPTIONS.iter().map(|s| (*s).to_string()).collect();
                let cur_step = inst.get_str("step_size", "5%");
                r2.selected = STEP_OPTIONS.iter().position(|s| *s == cur_step).unwrap_or(1);
                rows.push(r2);

                let mut r3 = BridgeConfigRow::new(3, "SwitchRow", "Include Bots");
                r3.subtitle = "Include bot accounts in the speaker cycling list".into();
                r3.active = inst.get_bool("include_bots", false);
                rows.push(r3);

                let mut r4 = BridgeConfigRow::new(4, "ActionRow", "Call Mixer Controls");
                r4.subtitle = "Turn dial: participant volume · Press dial: mute · Hold dial: reset 100% · Tap avatar: mute · Tap bar: jump vol · Tap right/key: next speaker".into();
                rows.push(r4);
            }

            _ => {}
        }

        rows
    }

    fn emit_all_config_rows(&self, emitter: &HostEmitter) {
        for (slot, inst) in &self.slots {
            let rows = self.build_action_config_rows(slot, inst);
            emitter.emit(&BridgeEvent::ActionConfigRows {
                slot: slot.clone(),
                rows,
            });
        }
        emitter.emit(&BridgeEvent::PluginSettingsRows {
            plugin_id: PLUGIN_ID.to_string(),
            rows: self.build_plugin_settings_rows(),
        });
    }

    fn hydrate_slot_resources(&self, inst: &SlotInstance) {
        let st = self.discord.state.read().unwrap().clone();
        if !st.is_online() {
            return;
        }
        let stem = action_stem(&inst.action_id);
        let gid = inst.get_str("guild_id", "");
        match stem {
            "VoiceChannelAction" | "TextChannelAction" | "CallMixerAction" => {
                if !gid.is_empty() && !st.guild_channels.contains_key(&gid) {
                    self.discord.fetch_guild_channels(&gid);
                }
            }
            "SoundboardAction" => {
                if !gid.is_empty() && !st.guild_sounds.contains_key(&gid) {
                    self.discord.fetch_guild_sounds(&gid);
                }
            }
            "ServerStatusAction" => {
                if !gid.is_empty() {
                    self.discord.fetch_guild_stats(&gid);
                }
            }
            "PushToTalkAction" => {
                if inst.get_bool("mute_on_connect", true) && !inst.ptt_talking {
                    self.discord.set_voice_mute(true);
                }
            }
            _ => {}
        }
    }

    fn filtered_participants(&self, inst: &SlotInstance, st: &DiscordState) -> Vec<CallParticipant> {
        if !self.is_matching_call(inst, st) {
            return Vec::new();
        }
        let include_bots = inst.get_bool("include_bots", false);
        st.participants
            .iter()
            .filter(|p| !p.suppressed && (include_bots || !p.is_bot))
            .cloned()
            .collect()
    }

    fn is_matching_call(&self, inst: &SlotInstance, st: &DiscordState) -> bool {
        let Some(ref active_cid) = st.active_voice_channel_id else {
            return false;
        };
        let target_gid = inst.get_str("guild_id", "");
        let target_cid = inst.get_str("channel_id", "");
        if target_gid.is_empty() && target_cid.is_empty() {
            return true;
        }
        if !target_cid.is_empty() {
            return active_cid == &target_cid;
        }
        st.active_voice_guild_id.as_deref() == Some(target_gid.as_str())
    }

    fn selected_participant<'a>(
        inst: &mut SlotInstance,
        list: &'a [CallParticipant],
    ) -> Option<&'a CallParticipant> {
        if list.is_empty() {
            inst.mixer_cursor = 0;
            inst.mixer_pinned_uid = None;
            return None;
        }
        if let Some(ref pinned) = inst.mixer_pinned_uid {
            if let Some(pos) = list.iter().position(|p| &p.user_id == pinned) {
                inst.mixer_cursor = pos;
            } else {
                inst.mixer_cursor = inst.mixer_cursor.min(list.len() - 1);
                inst.mixer_pinned_uid = Some(list[inst.mixer_cursor].user_id.clone());
            }
        } else {
            inst.mixer_cursor = inst.mixer_cursor.min(list.len() - 1);
            inst.mixer_pinned_uid = Some(list[inst.mixer_cursor].user_id.clone());
        }
        list.get(inst.mixer_cursor)
    }

    fn target_dial_volume(&mut self, slot: &str, st: &DiscordState) -> Option<f32> {
        if !is_dial_slot(slot) && action_stem(&self.slots.get(slot)?.action_id) != "CallMixerAction" {
            return None;
        }
        let stem = action_stem(&self.slots.get(slot)?.action_id).to_string();
        match stem.as_str() {
            "MuteAction" if is_dial_slot(slot) => Some(st.input_volume as f32),
            "DeafenAction" if is_dial_slot(slot) => Some(st.output_volume as f32),
            "CallMixerAction" => {
                let inst_clone = self.slots.get(slot)?.clone();
                let list = self.filtered_participants(&inst_clone, st);
                let inst = self.slots.get_mut(slot)?;
                Self::selected_participant(inst, &list).map(|p| p.volume as f32)
            }
            _ => None,
        }
    }

    fn compute_key_state(&self, slot: &str, inst: &SlotInstance, st: &DiscordState) -> Option<usize> {
        if is_dial_slot(slot) {
            return None;
        }
        let stem = action_stem(&inst.action_id);
        let is_two_state = matches!(
            stem,
            "MuteAction"
                | "DeafenAction"
                | "PushToTalkAction"
                | "InputModeAction"
                | "VideoAction"
                | "ScreenShareAction"
                | "VoiceChannelAction"
        );
        if !is_two_state {
            return None;
        }
        if !st.is_online() {
            return Some(0);
        }
        let on = match stem {
            "MuteAction" => st.mute,
            "DeafenAction" => st.deaf,
            "PushToTalkAction" => inst.ptt_talking,
            "InputModeAction" => st.input_mode == "PUSH_TO_TALK",
            "VideoAction" => st.video_enabled,
            "ScreenShareAction" => st.screen_sharing,
            "VoiceChannelAction" => {
                let target_cid = inst.get_str("channel_id", "");
                !target_cid.is_empty() && st.active_voice_channel_id.as_deref() == Some(target_cid.as_str())
            }
            _ => false,
        };
        Some(if on { 1 } else { 0 })
    }

    fn render_state_preview_pixmap(&self, inst: &SlotInstance, st: &DiscordState, state_idx: usize) -> Pixmap {
        let on = state_idx == 1;
        let custom = if st.is_online()
            && action_stem(&inst.action_id) == "VoiceChannelAction"
            && !on
            && inst.get_bool("use_server_icon", false)
        {
            let gid = inst.get_str("guild_id", "");
            if !gid.is_empty() {
                self.discord.cached_guild_icon_path(&gid)
            } else {
                None
            }
        } else {
            None
        };
        render_two_state_preview_pixmap(&self.assets, &inst.action_id, st, state_idx, custom.as_deref())
    }

    /// Computes desired `(top_label, bottom_label, bottom_font_size)` for LCD keys.
    /// Dial strips and graphic-heavy keys (ServerStatus/Notification/CallMixer) clear labels so
    /// typography is never doubled.
    fn compute_slot_labels(
        &self,
        slot: &str,
        inst: &SlotInstance,
        st: &DiscordState,
    ) -> (String, String, Option<u32>) {
        if is_dial_slot(slot) {
            return (String::new(), String::new(), None);
        }
        let online = st.is_online();
        let stem = action_stem(&inst.action_id);

        if let Some(tr) = inst.active_transient_label() {
            if stem != "NotificationAction" {
                return (String::new(), tr.to_string(), Some(11));
            }
        }

        match stem {
            "MuteAction" => {
                if !online {
                    (String::new(), "Disconnected".into(), Some(12))
                } else if st.mute {
                    (String::new(), "mute".into(), Some(12))
                } else {
                    (String::new(), "unmute".into(), Some(12))
                }
            }
            "DeafenAction" => {
                if !online {
                    (String::new(), "Disconnected".into(), Some(12))
                } else if st.deaf {
                    (String::new(), "deafen".into(), Some(12))
                } else {
                    (String::new(), "undeafen".into(), Some(12))
                }
            }
            "PushToTalkAction" => {
                if !online {
                    (String::new(), "Disconnected".into(), Some(12))
                } else {
                    (String::new(), "Push To Talk".into(), Some(12))
                }
            }
            "InputModeAction" => {
                if !online {
                    (String::new(), "Disconnected".into(), Some(12))
                } else if st.input_mode == "VOICE_ACTIVITY" {
                    (String::new(), "Voice Activity".into(), Some(12))
                } else {
                    (String::new(), "Push To Talk".into(), Some(12))
                }
            }
            "VideoAction" => {
                if !online {
                    (String::new(), "Disconnected".into(), Some(12))
                } else if st.video_enabled {
                    (String::new(), "Camera On".into(), Some(12))
                } else {
                    (String::new(), "Camera Off".into(), Some(12))
                }
            }
            "ScreenShareAction" => {
                if !online {
                    (String::new(), "Disconnected".into(), Some(12))
                } else if st.screen_sharing {
                    (String::new(), "Live".into(), Some(12))
                } else {
                    (String::new(), "Screen Share".into(), Some(12))
                }
            }
            "SoundboardAction" => {
                if !online {
                    (String::new(), "Disconnected".into(), Some(12))
                } else {
                    let gid = inst.get_str("guild_id", "");
                    let sid = inst.get_str("sound_id", "");
                    let sname = st
                        .find_sound(&gid, &sid)
                        .map(|s| s.name)
                        .unwrap_or_else(|| inst.get_str("sound_name", ""));
                    (String::new(), sname, Some(12))
                }
            }
            "VoiceChannelAction" | "TextChannelAction" => {
                if !online {
                    (String::new(), "Disconnected".into(), Some(12))
                } else {
                    let gid = inst.get_str("guild_id", "");
                    let cid = inst.get_str("channel_id", "");
                    let gname = st
                        .guild_name(&gid)
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| inst.get_str("guild_name", ""));
                    let cname = st
                        .guild_channels
                        .get(&gid)
                        .and_then(|chs| chs.iter().find(|c| c.id == cid))
                        .map(|c| c.name.clone())
                        .unwrap_or_else(|| inst.get_str("channel_name", ""));
                    (gname, cname, Some(12))
                }
            }
            "ServerStatusAction" | "NotificationAction" | "CallMixerAction" => {
                if !online {
                    (String::new(), "Disconnected".into(), Some(12))
                } else {
                    (String::new(), String::new(), None)
                }
            }
            _ => (String::new(), String::new(), None),
        }
    }

    fn render_slot_pixmap(&mut self, slot: &str, st: &DiscordState) -> Pixmap {
        let online = st.is_online();
        let is_dial = is_dial_slot(slot);
        let Some(inst_ro) = self.slots.get(slot).cloned() else {
            return Pixmap::new(if is_dial { 200 } else { 144 }, if is_dial { 100 } else { 144 }).unwrap();
        };
        let stem = action_stem(&inst_ro.action_id);
        let clip = inst_ro.clip.as_ref();
        let eff = inst_ro.effect;
        let hold = inst_ro.hold_progress();

        match stem {
            "MuteAction" => {
                if is_dial {
                    let vol = if inst_ro.vol_initialized {
                        inst_ro.display_vol
                    } else {
                        st.input_volume as f32
                    };
                    render_mute_dial(online, st.mute, vol, eff)
                } else if !online {
                    render_animated_or_static_key(&self.assets, "mute_disconnected.png", None, None, None, eff, 0.0)
                } else {
                    let (file, rest) = if st.mute {
                        ("mute.png", Some((AnimClip::Mute, 40)))
                    } else {
                        ("unmute.png", Some((AnimClip::Mute, 0)))
                    };
                    render_animated_or_static_key(&self.assets, file, rest, None, clip, eff, 0.0)
                }
            }

            "DeafenAction" => {
                if is_dial {
                    let vol = if inst_ro.vol_initialized {
                        inst_ro.display_vol
                    } else {
                        st.output_volume as f32
                    };
                    render_deafen_dial(online, st.deaf, vol, eff)
                } else if !online {
                    render_animated_or_static_key(&self.assets, "deafen_disconnected.png", None, None, None, eff, 0.0)
                } else {
                    let (file, rest) = if st.deaf {
                        ("deafen.png", Some((AnimClip::Deafen, 40)))
                    } else {
                        ("undeafen.png", Some((AnimClip::Deafen, 0)))
                    };
                    render_animated_or_static_key(&self.assets, file, rest, None, clip, eff, 0.0)
                }
            }

            "PushToTalkAction" => {
                if !online {
                    render_animated_or_static_key(&self.assets, "push_to_talk_disconnected.png", None, None, None, eff, 0.0)
                } else {
                    let (file, rest) = if inst_ro.ptt_talking {
                        ("push_to_talk_talking.png", Some((AnimClip::PushToTalk, 33)))
                    } else {
                        ("push_to_talk.png", Some((AnimClip::PushToTalk, 0)))
                    };
                    render_animated_or_static_key(&self.assets, file, rest, None, clip, eff, 0.0)
                }
            }

            "InputModeAction" => {
                let is_va = st.input_mode == "VOICE_ACTIVITY";
                if !online {
                    let file = if is_va {
                        "input_voice_activity_disconnected.png"
                    } else {
                        "input_push_to_talk_disconnected.png"
                    };
                    render_animated_or_static_key(&self.assets, file, None, None, None, eff, 0.0)
                } else {
                    let (file, rest) = if is_va {
                        ("input_voice_activity.png", Some((AnimClip::InputMode, 0)))
                    } else {
                        ("input_push_to_talk.png", Some((AnimClip::InputMode, 42)))
                    };
                    render_animated_or_static_key(&self.assets, file, rest, None, clip, eff, 0.0)
                }
            }

            "VideoAction" => {
                if !online {
                    render_animated_or_static_key(&self.assets, "camera_disconnected.png", None, None, None, eff, 0.0)
                } else {
                    let file = if st.video_enabled {
                        "camera_on.png"
                    } else {
                        "camera_off.png"
                    };
                    render_animated_or_static_key(&self.assets, file, None, None, None, eff, 0.0)
                }
            }

            "ScreenShareAction" => {
                if !online {
                    render_animated_or_static_key(&self.assets, "screenshare_disconnected.png", None, None, None, eff, 0.0)
                } else {
                    let file = if st.screen_sharing {
                        "screenshare_active.png"
                    } else {
                        "screenshare.png"
                    };
                    render_animated_or_static_key(&self.assets, file, None, None, None, eff, 0.0)
                }
            }

            "SoundboardAction" => {
                let gid = inst_ro.get_str("guild_id", "");
                let sid = inst_ro.get_str("sound_id", "");
                let emoji_path = if online && !sid.is_empty() {
                    st.find_sound(&gid, &sid).and_then(|meta| {
                        self.discord.cached_sound_icon_path(
                            &sid,
                            meta.emoji_id.as_deref(),
                            meta.emoji_name.as_deref(),
                        )
                    })
                } else {
                    None
                };
                render_soundboard_key(&self.assets, online, emoji_path.as_deref(), clip, eff)
            }

            "VoiceChannelAction" => {
                let gid = inst_ro.get_str("guild_id", "");
                if is_dial {
                    let gname = st
                        .guild_name(&gid)
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| inst_ro.get_str("guild_name", ""));
                    let chs = st.voice_channels_for_guild(&gid);
                    render_voice_channel_dial(
                        online,
                        &gname,
                        &chs,
                        inst_ro.voice_dial_cursor,
                        st.active_voice_channel_id.as_deref(),
                        eff,
                    )
                } else {
                    let cid = inst_ro.get_str("channel_id", "");
                    let is_active = online
                        && !cid.is_empty()
                        && st.active_voice_channel_id.as_deref() == Some(cid.as_str());
                    if !online {
                        render_animated_or_static_key(
                            &self.assets,
                            "voice_channel_disconnected.png",
                            None,
                            None,
                            None,
                            eff,
                            0.0,
                        )
                    } else if is_active {
                        render_animated_or_static_key(
                            &self.assets,
                            "voice_channel_active.png",
                            None,
                            None,
                            clip,
                            eff,
                            0.0,
                        )
                    } else {
                        let custom = if inst_ro.get_bool("use_server_icon", false) && !gid.is_empty() {
                            self.discord.cached_guild_icon_path(&gid)
                        } else {
                            None
                        };
                        render_animated_or_static_key(
                            &self.assets,
                            "voice_channel.png",
                            Some((AnimClip::VoiceChannel, 0)),
                            custom.as_deref(),
                            clip,
                            eff,
                            0.0,
                        )
                    }
                }
            }

            "TextChannelAction" => {
                if !online {
                    render_animated_or_static_key(&self.assets, "text_channel_disconnected.png", None, None, None, eff, 0.0)
                } else {
                    let gid = inst_ro.get_str("guild_id", "");
                    let custom = if inst_ro.get_bool("use_server_icon", false) && !gid.is_empty() {
                        self.discord.cached_guild_icon_path(&gid)
                    } else {
                        None
                    };
                    render_animated_or_static_key(
                        &self.assets,
                        "text_channel.png",
                        Some((AnimClip::TextChannel, 0)),
                        custom.as_deref(),
                        clip,
                        eff,
                        0.0,
                    )
                }
            }

            "ServerStatusAction" => {
                let gid = inst_ro.get_str("guild_id", "");
                let use_icon = inst_ro.get_bool("use_server_icon", true);
                let count_unread_chs = inst_ro.get_bool("count_unread_channels", false);
                let icon_path = if online && use_icon && !gid.is_empty() {
                    self.discord.cached_guild_icon_path(&gid)
                } else {
                    None
                };
                let mentions = st.server_unreads.get(&gid).copied().unwrap_or(0);
                let unread_chs = if count_unread_chs {
                    st.server_unread_channels.get(&gid).copied().unwrap_or(0)
                } else {
                    0
                };
                let badge_count = mentions.saturating_add(unread_chs);
                let online_cnt = st.server_online.get(&gid).copied().unwrap_or(0);
                render_server_status_key(
                    &self.assets,
                    online,
                    !gid.is_empty(),
                    icon_path.as_deref(),
                    badge_count,
                    online_cnt,
                    clip,
                    eff,
                )
            }

            "NotificationAction" => {
                let total = st.total_unread_notifications();
                let avatar_path = if online && !st.unread_notifications.is_empty() {
                    let idx = inst_ro.notif_cursor % st.unread_notifications.len();
                    let active = &st.unread_notifications[idx];
                    self.discord.cached_avatar_path(
                        &active.author_id,
                        active.avatar_hash.as_deref(),
                        active.icon_url.as_deref(),
                    )
                } else {
                    None
                };
                let cleared = inst_ro.active_transient_label() == Some("Cleared");
                render_notification_key(
                    &self.assets,
                    online,
                    total,
                    avatar_path.as_deref(),
                    cleared,
                    clip,
                    eff,
                    hold,
                )
            }

            "CallMixerAction" => {
                let in_call = self.is_matching_call(&inst_ro, st);
                let list = self.filtered_participants(&inst_ro, st);
                let gid = inst_ro.get_str("guild_id", "");
                let gname = st
                    .guild_name(&gid)
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| inst_ro.get_str("guild_name", ""));
                let server_icon = if !gid.is_empty() {
                    self.discord.cached_guild_icon_path(&gid)
                } else {
                    None
                };
                let (selected_opt, sel_idx, display_vol) = {
                    let inst_mut = self.slots.get_mut(slot).unwrap();
                    let sel = Self::selected_participant(inst_mut, &list).cloned();
                    let dv = if let Some(ref p) = sel {
                        if !inst_mut.vol_initialized {
                            inst_mut.display_vol = p.volume as f32;
                            inst_mut.vol_initialized = true;
                        }
                        inst_mut.display_vol
                    } else {
                        0.0
                    };
                    (sel, inst_mut.mixer_cursor, dv)
                };
                let (avatar_path, is_speaking) = if let Some(ref p) = selected_opt {
                    let av = self.discord.cached_avatar_path(
                        &p.user_id,
                        p.avatar_hash.as_deref(),
                        None,
                    );
                    let spk = st.speaking_users.contains(&p.user_id);
                    (av, spk)
                } else {
                    (None, false)
                };

                if is_dial {
                    render_call_mixer_dial(
                        &self.assets,
                        online,
                        in_call,
                        &gname,
                        server_icon.as_deref(),
                        selected_opt.as_ref(),
                        avatar_path.as_deref(),
                        is_speaking,
                        display_vol,
                        sel_idx,
                        list.len(),
                        eff,
                        hold,
                    )
                } else {
                    render_call_mixer_key(
                        &self.assets,
                        online,
                        in_call,
                        &gname,
                        server_icon.as_deref(),
                        selected_opt.as_ref(),
                        avatar_path.as_deref(),
                        is_speaking,
                        display_vol,
                        sel_idx,
                        list.len(),
                        clip,
                        eff,
                    )
                }
            }

            _ => Pixmap::new(if is_dial { 200 } else { 144 }, if is_dial { 100 } else { 144 }).unwrap(),
        }
    }

    fn emit_labels_if_changed(&mut self, slot: &str, st: &DiscordState, emitter: &HostEmitter, force: bool) {
        let Some(inst) = self.slots.get(slot).cloned() else {
            return;
        };
        let (top, bottom, bottom_fs) = self.compute_slot_labels(slot, &inst, st);
        if let Some(m) = self.slots.get_mut(slot) {
            if force || m.last_top_label.as_deref() != Some(top.as_str()) {
                emitter.set_label(slot, "top", &top, if top.is_empty() { None } else { Some(11) });
                m.last_top_label = Some(top);
            }
            if force || m.last_bottom_label.as_deref() != Some(bottom.as_str()) {
                emitter.set_label(slot, "bottom", &bottom, bottom_fs);
                m.last_bottom_label = Some(bottom);
            }
        }
    }

    /// Fast-path check: returns `(AnimClip, frame_idx)` when a live key frame is a pure
    /// un-overlaid GIF frame so we can emit its cached Base64 PNG with zero re-encoding.
    fn pure_gif_frame_for_slot(&self, slot: &str, st: &DiscordState) -> Option<(AnimClip, usize)> {
        if is_dial_slot(slot) || !st.is_online() {
            return None;
        }
        let inst = self.slots.get(slot)?;
        if inst.hold_progress() > 0.01 {
            return None;
        }
        let stem = action_stem(&inst.action_id);
        match stem {
            "MuteAction" => Some(match inst.clip.as_ref() {
                Some(cp) => (cp.clip, cp.current_frame_idx()),
                None => (AnimClip::Mute, if st.mute { 40 } else { 0 }),
            }),
            "DeafenAction" => Some(match inst.clip.as_ref() {
                Some(cp) => (cp.clip, cp.current_frame_idx()),
                None => (AnimClip::Deafen, if st.deaf { 40 } else { 0 }),
            }),
            "PushToTalkAction" => Some(match inst.clip.as_ref() {
                Some(cp) => (cp.clip, cp.current_frame_idx()),
                None => (AnimClip::PushToTalk, if inst.ptt_talking { 33 } else { 0 }),
            }),
            "InputModeAction" => Some(match inst.clip.as_ref() {
                Some(cp) => (cp.clip, cp.current_frame_idx()),
                None => (
                    AnimClip::InputMode,
                    if st.input_mode == "PUSH_TO_TALK" { 42 } else { 0 },
                ),
            }),
            "SoundboardAction" => {
                let gid = inst.get_str("guild_id", "");
                let sid = inst.get_str("sound_id", "");
                let has_emoji = st
                    .find_sound(&gid, &sid)
                    .and_then(|s| {
                        self.discord.cached_sound_icon_path(
                            &s.sound_id,
                            s.emoji_id.as_deref(),
                            s.emoji_name.as_deref(),
                        )
                    })
                    .is_some();
                if has_emoji {
                    return None;
                }
                inst.clip.as_ref().map(|cp| (cp.clip, cp.current_frame_idx()))
            }
            "VoiceChannelAction" => {
                let gid = inst.get_str("guild_id", "");
                let use_srv = inst.get_bool("use_server_icon", false);
                if use_srv && !gid.is_empty() && self.discord.cached_guild_icon_path(&gid).is_some() {
                    return None;
                }
                inst.clip.as_ref().map(|cp| (cp.clip, cp.current_frame_idx()))
            }
            "TextChannelAction" => {
                let gid = inst.get_str("guild_id", "");
                let use_srv = inst.get_bool("use_server_icon", false);
                if use_srv && !gid.is_empty() && self.discord.cached_guild_icon_path(&gid).is_some() {
                    return None;
                }
                inst.clip.as_ref().map(|cp| (cp.clip, cp.current_frame_idx()))
            }
            "NotificationAction" => {
                let cleared = inst.active_transient_label() == Some("Cleared");
                if cleared && st.total_unread_notifications() == 0 {
                    return None;
                }
                inst.clip.as_ref().map(|cp| (cp.clip, cp.current_frame_idx()))
            }
            "CallMixerAction" => {
                if self.is_matching_call(inst, st) {
                    return None;
                }
                inst.clip.as_ref().map(|cp| (cp.clip, cp.current_frame_idx()))
            }
            _ => None,
        }
    }

    fn emit_live_frame_for_slot(&mut self, slot: &str, st: &DiscordState, emitter: &HostEmitter) {
        if let Some((clip, frame_idx)) = self.pure_gif_frame_for_slot(slot, st) {
            if let Some(b64) = self.assets.gif_frame_png_b64(clip, frame_idx) {
                emitter.set_frame_png_b64(slot, (*b64).clone());
                return;
            }
        }
        let pm = self.render_slot_pixmap(slot, st);
        emitter.set_frame_pixmap(slot, &pm);
    }

    fn render_and_emit_slot(&mut self, slot: &str, emitter: &HostEmitter, persist_resting: bool) {
        let st = self.discord.state.read().unwrap().clone();
        let Some(inst) = self.slots.get(slot).cloned() else {
            return;
        };

        let desired_state = self.compute_key_state(slot, &inst, &st);
        let state_changed = desired_state.is_some() && desired_state != inst.last_emitted_state;

        if persist_resting || !inst.resting_sent {
            if let Some(live_st) = desired_state {
                // Populate BOTH State 0 and State 1 default previews so Ballista's Appearance panel
                // shows accurate defaults while skipping any state with a user custom icon.
                for st_idx in 0..=1 {
                    let preview_pm = self.render_state_preview_pixmap(&inst, &st, st_idx);
                    if let Some(path) =
                        write_png_atomic(&self.cache_dir, &format!("discord_{slot}_s{st_idx}"), &preview_pm)
                    {
                        emitter.set_media_for_state(slot, st_idx, &path.to_string_lossy(), Some(1.0));
                    }
                }
                emitter.set_state(slot, live_st);
                self.emit_labels_if_changed(slot, &st, emitter, true);
                self.emit_live_frame_for_slot(slot, &st, emitter);
                if let Some(m) = self.slots.get_mut(slot) {
                    m.resting_sent = true;
                    m.last_emitted_state = Some(live_st);
                }
            } else {
                let pm = self.render_slot_pixmap(slot, &st);
                if let Some(path) = write_png_atomic(&self.cache_dir, &format!("discord_{slot}"), &pm) {
                    emitter.set_media(slot, &path.to_string_lossy(), Some(1.0));
                    self.emit_labels_if_changed(slot, &st, emitter, true);
                    emitter.set_frame_pixmap(slot, &pm);
                    if let Some(m) = self.slots.get_mut(slot) {
                        m.resting_sent = true;
                    }
                } else {
                    self.emit_labels_if_changed(slot, &st, emitter, true);
                }
            }
        } else {
            if let Some(live_st) = desired_state {
                if state_changed {
                    emitter.set_state(slot, live_st);
                    if let Some(m) = self.slots.get_mut(slot) {
                        m.last_emitted_state = Some(live_st);
                    }
                }
            }
            self.emit_labels_if_changed(slot, &st, emitter, false);
            self.emit_live_frame_for_slot(slot, &st, emitter);
        }
    }

    fn slot_state_signature(&self, slot: &str, inst: &SlotInstance, st: &DiscordState) -> String {
        let stem = action_stem(&inst.action_id);
        let online = st.is_online();
        let is_dial = is_dial_slot(slot);
        let base = format!(
            "{online}|{is_dial}|{}|{:?}",
            inst.hold_progress() > 0.01,
            inst.active_transient_label()
        );
        match stem {
            "MuteAction" => format!("{base}|{}|{:.0}", st.mute, st.input_volume),
            "DeafenAction" => format!("{base}|{}|{:.0}", st.deaf, st.output_volume),
            "PushToTalkAction" => format!("{base}|{}", inst.ptt_talking),
            "InputModeAction" => format!("{base}|{}", st.input_mode),
            "VideoAction" => format!("{base}|{}|{}", st.video_enabled, st.active_voice_channel_id.is_some()),
            "ScreenShareAction" => format!("{base}|{}|{}", st.screen_sharing, st.active_voice_channel_id.is_some()),
            "SoundboardAction" => {
                let gid = inst.get_str("guild_id", "");
                let sid = inst.get_str("sound_id", "");
                let has_meta = st.find_sound(&gid, &sid).is_some();
                let has_icon = !sid.is_empty() && self.discord.has_cached_asset("soundboard_icons", &sid);
                format!("{base}|{gid}|{sid}|{has_meta}|{has_icon}|{}", st.soundboard_rpc_unsupported)
            }
            "VoiceChannelAction" => {
                let gid = inst.get_str("guild_id", "");
                let use_icon = inst.get_bool("use_server_icon", false);
                let has_icon = use_icon && self.discord.has_cached_asset("guild_icons", &gid);
                format!(
                    "{base}|{gid}|{}|{use_icon}|{has_icon}|{}|{:?}",
                    inst.get_str("channel_id", ""),
                    inst.voice_dial_cursor,
                    st.active_voice_channel_id,
                )
            }
            "TextChannelAction" => {
                let gid = inst.get_str("guild_id", "");
                let use_icon = inst.get_bool("use_server_icon", false);
                let has_icon = use_icon && self.discord.has_cached_asset("guild_icons", &gid);
                format!(
                    "{base}|{gid}|{}|{use_icon}|{has_icon}",
                    inst.get_str("channel_id", ""),
                )
            }
            "ServerStatusAction" => {
                let gid = inst.get_str("guild_id", "");
                let use_icon = inst.get_bool("use_server_icon", true);
                let has_icon = use_icon && self.discord.has_cached_asset("guild_icons", &gid);
                let count_unread_chs = inst.get_bool("count_unread_channels", false);
                format!(
                    "{base}|{gid}|{use_icon}|{has_icon}|{count_unread_chs}|{:?}|{:?}|{:?}",
                    st.server_unreads.get(&gid),
                    if count_unread_chs {
                        st.server_unread_channels.get(&gid)
                    } else {
                        None
                    },
                    st.server_online.get(&gid),
                )
            }
            "NotificationAction" => {
                let active_aid = if !st.unread_notifications.is_empty() {
                    let idx = inst.notif_cursor % st.unread_notifications.len();
                    st.unread_notifications[idx].author_id.as_str()
                } else {
                    ""
                };
                let has_av = !active_aid.is_empty() && self.discord.has_cached_asset("avatars", active_aid);
                format!(
                    "{base}|{}|{}|{}|{active_aid}|{has_av}",
                    st.total_unread_notifications(),
                    st.unread_notifications.len(),
                    inst.notif_cursor,
                )
            }
            "CallMixerAction" => {
                let list = self.filtered_participants(inst, st);
                let sel_uid = list
                    .get(inst.mixer_cursor.min(list.len().saturating_sub(1)))
                    .map(|p| {
                        let has_av = self.discord.has_cached_asset("avatars", &p.user_id);
                        (p.user_id.as_str(), p.volume, p.mute, st.speaking_users.contains(&p.user_id), has_av)
                    });
                format!(
                    "{base}|{}|{}|{}|{:?}|{:?}",
                    inst.get_str("guild_id", ""),
                    inst.get_str("channel_id", ""),
                    list.len(),
                    st.active_voice_channel_id,
                    sel_uid,
                )
            }
            _ => base,
        }
    }

    fn render_all_slots(&mut self, emitter: &HostEmitter, persist_resting: bool) {
        let st = self.discord.state.read().unwrap().clone();
        let keys: Vec<String> = self.slots.keys().cloned().collect();
        for slot in keys {
            let Some(inst) = self.slots.get(&slot).cloned() else {
                continue;
            };
            let sig = self.slot_state_signature(&slot, &inst, &st);
            if persist_resting || sig != inst.last_static_sig || !inst.resting_sent {
                if let Some(m) = self.slots.get_mut(&slot) {
                    m.last_static_sig = sig;
                }
                self.render_and_emit_slot(&slot, emitter, persist_resting);
            }
        }
    }

    fn handle_key_event(&mut self, slot: &str, is_down: bool, emitter: &HostEmitter) {
        let st = self.discord.state.read().unwrap().clone();
        let Some(inst_ro) = self.slots.get(slot).cloned() else {
            return;
        };
        let stem = action_stem(&inst_ro.action_id);

        match stem {
            "MuteAction" if is_down => {
                if !st.is_online() {
                    return;
                }
                let next = !st.mute;
                self.discord.set_voice_mute(next);
                if let Some(m) = self.slots.get_mut(slot) {
                    m.trigger_clip(if next { ClipPlayback::mute_on() } else { ClipPlayback::mute_off() });
                }
                self.render_and_emit_slot(slot, emitter, false);
            }

            "DeafenAction" if is_down => {
                if !st.is_online() {
                    return;
                }
                let next = !st.deaf;
                self.discord.set_voice_deaf(next);
                if let Some(m) = self.slots.get_mut(slot) {
                    m.trigger_clip(if next { ClipPlayback::deafen_on() } else { ClipPlayback::deafen_off() });
                }
                self.render_and_emit_slot(slot, emitter, false);
            }

            "PushToTalkAction" => {
                if !st.is_online() {
                    return;
                }
                if is_down {
                    self.discord.set_voice_mute(false);
                    if let Some(m) = self.slots.get_mut(slot) {
                        m.ptt_talking = true;
                        m.trigger_clip(ClipPlayback::ptt_down());
                    }
                } else {
                    self.discord.set_voice_mute(true);
                    if let Some(m) = self.slots.get_mut(slot) {
                        m.ptt_talking = false;
                        m.trigger_clip(ClipPlayback::ptt_up());
                    }
                }
                self.render_and_emit_slot(slot, emitter, false);
            }

            "InputModeAction" if is_down => {
                if !st.is_online() {
                    return;
                }
                let to_ptt = st.input_mode != "PUSH_TO_TALK";
                let next = if to_ptt { "PUSH_TO_TALK" } else { "VOICE_ACTIVITY" };
                self.discord.set_voice_input_mode(next);
                if let Some(m) = self.slots.get_mut(slot) {
                    m.trigger_clip(if to_ptt {
                        ClipPlayback::input_to_ptt()
                    } else {
                        ClipPlayback::input_to_va()
                    });
                }
                self.render_and_emit_slot(slot, emitter, false);
            }

            "VideoAction" if is_down => {
                if !st.is_online() {
                    return;
                }
                if st.active_voice_channel_id.is_none() {
                    if let Some(m) = self.slots.get_mut(slot) {
                        m.set_transient_label("Join Voice First", 2.0);
                        m.trigger_effect(AnimKind::Flash, DISCORD_RED);
                    }
                    self.render_and_emit_slot(slot, emitter, false);
                    return;
                }
                let next = !st.video_enabled;
                self.discord.set_video_enabled(slot, next);
                if let Some(m) = self.slots.get_mut(slot) {
                    m.trigger_effect(
                        AnimKind::Flash,
                        if next { DISCORD_GREEN } else { DISCORD_BLURPLE },
                    );
                }
                self.render_and_emit_slot(slot, emitter, false);
            }

            "ScreenShareAction" if is_down => {
                if self.discord.config_snapshot().client_mode == ClientMode::OfficialIpc {
                    let hotkey = self
                        .slots
                        .get(slot)
                        .map(|m| m.get_str("hotkey", "Ctrl+Alt+Shift+F9"))
                        .unwrap_or_else(|| "Ctrl+Alt+Shift+F9".into());
                    if !hotkey.trim().is_empty() {
                        uinput_hotkey::fire_hotkey_async(hotkey);
                        if let Some(m) = self.slots.get_mut(slot) {
                            m.trigger_effect(
                                AnimKind::Flash,
                                if st.screen_sharing { DISCORD_BLURPLE } else { DISCORD_GREEN },
                            );
                        }
                        self.render_and_emit_slot(slot, emitter, false);
                        return;
                    }
                }
                if !st.is_online() {
                    return;
                }
                if st.active_voice_channel_id.is_none() {
                    if let Some(m) = self.slots.get_mut(slot) {
                        m.set_transient_label("Join Voice First", 2.0);
                        m.trigger_effect(AnimKind::Flash, DISCORD_RED);
                    }
                    self.render_and_emit_slot(slot, emitter, false);
                    return;
                }
                self.discord.toggle_screen_share(slot);
                if let Some(m) = self.slots.get_mut(slot) {
                    m.trigger_effect(
                        AnimKind::Flash,
                        if st.screen_sharing { DISCORD_BLURPLE } else { DISCORD_GREEN },
                    );
                }
                self.render_and_emit_slot(slot, emitter, false);
            }

            "SoundboardAction" if is_down => {
                if !st.is_online() {
                    return;
                }
                let sid = inst_ro.get_str("sound_id", "");
                let gid = inst_ro.get_str("guild_id", "");
                if sid.is_empty() {
                    return;
                }
                self.discord.play_soundboard_sound(slot, &sid, &gid);
                if let Some(m) = self.slots.get_mut(slot) {
                    m.trigger_clip(ClipPlayback::soundboard_blast());
                    m.trigger_effect(AnimKind::SoundRipple, DISCORD_BLURPLE);
                }
                self.render_and_emit_slot(slot, emitter, false);
            }

            "VoiceChannelAction" if is_down => {
                if !st.is_online() {
                    return;
                }
                let cid = inst_ro.get_str("channel_id", "");
                if cid.is_empty() {
                    return;
                }
                let leaving = st.active_voice_channel_id.as_deref() == Some(cid.as_str());
                if leaving {
                    self.discord.select_voice_channel(None);
                } else {
                    self.discord.select_voice_channel(Some(cid));
                }
                if let Some(m) = self.slots.get_mut(slot) {
                    m.trigger_clip(if leaving {
                        ClipPlayback::voice_leave()
                    } else {
                        ClipPlayback::voice_join()
                    });
                    m.trigger_effect(
                        AnimKind::Flash,
                        if leaving { [148, 155, 164, 255] } else { DISCORD_GREEN },
                    );
                }
                self.render_and_emit_slot(slot, emitter, false);
            }

            "TextChannelAction" if is_down => {
                if !st.is_online() {
                    return;
                }
                let cid = inst_ro.get_str("channel_id", "");
                if cid.is_empty() {
                    return;
                }
                self.discord.select_text_channel(cid.clone());
                self.discord.clear_notifications_for_channel(&cid);
                if let Some(m) = self.slots.get_mut(slot) {
                    m.trigger_clip(ClipPlayback::text_channel_ping());
                    m.trigger_effect(AnimKind::Flash, DISCORD_BLURPLE);
                }
                self.render_and_emit_slot(slot, emitter, false);
            }

            "ServerStatusAction" if is_down => {
                let gid = inst_ro.get_str("guild_id", "");
                if !gid.is_empty() {
                    match self.discord.config_snapshot().client_mode {
                        ClientMode::OfficialIpc => {
                            open_discord_uri(&format!("discord:///channels/{gid}"));
                        }
                        ClientMode::ThirdPartyCdp | ClientMode::ThirdPartyPlugin => {
                            self.discord.select_guild(gid.clone());
                        }
                    }
                    self.discord.clear_server_unreads(&gid);
                    self.discord.clear_notifications_for_guild(&gid);
                    self.discord.fetch_guild_stats(&gid);
                }
                if let Some(m) = self.slots.get_mut(slot) {
                    m.trigger_clip(ClipPlayback::server_status_pulse());
                    m.trigger_effect(AnimKind::Flash, DISCORD_BLURPLE);
                }
                self.render_and_emit_slot(slot, emitter, false);
            }

            "NotificationAction" => {
                if is_down {
                    if let Some(m) = self.slots.get_mut(slot) {
                        m.key_down_at = Some(Instant::now());
                        m.hold_triggered = false;
                    }
                } else {
                    let was_held = self
                        .slots
                        .get_mut(slot)
                        .map(|m| {
                            m.key_down_at = None;
                            let h = m.hold_triggered;
                            m.hold_triggered = false;
                            h
                        })
                        .unwrap_or(false);
                    if !was_held {
                        let cursor = self.slots.get(slot).map(|m| m.notif_cursor).unwrap_or(0);
                        let popped = self.discord.pop_notification_at(cursor);
                        let cfg_mode = self.discord.config_snapshot().client_mode;
                        if let Some(notif) = popped {
                            if let Some(cid) = notif.channel_id.filter(|s| !s.is_empty()) {
                                if cfg_mode != ClientMode::OfficialIpc {
                                    self.discord.select_text_channel(cid);
                                } else {
                                    let gid = notif.guild_id.as_deref().unwrap_or("@me");
                                    open_discord_uri(&format!("discord:///channels/{gid}/{cid}"));
                                }
                            } else if cfg_mode == ClientMode::OfficialIpc {
                                open_discord_uri("discord:///channels/@me");
                            }
                        } else if cfg_mode == ClientMode::OfficialIpc {
                            open_discord_uri("discord:///channels/@me");
                        }
                        let remaining = self.discord.state.read().unwrap().total_unread_notifications();
                        if let Some(m) = self.slots.get_mut(slot) {
                            if remaining == 0 {
                                m.notif_cursor = 0;
                                m.trigger_clip(ClipPlayback::notification_clear());
                            } else {
                                m.trigger_effect(AnimKind::Flash, DISCORD_BLURPLE);
                            }
                        }
                        self.render_all_slots(emitter, false);
                    } else {
                        self.render_and_emit_slot(slot, emitter, false);
                    }
                }
            }

            "CallMixerAction" if is_down => {
                let list = self.filtered_participants(&inst_ro, &st);
                if list.is_empty() {
                    if let Some(m) = self.slots.get_mut(slot) {
                        m.trigger_clip(ClipPlayback::call_mixer_pulse());
                    }
                    self.render_and_emit_slot(slot, emitter, false);
                } else {
                    self.cycle_mixer_speaker(slot, 1, emitter);
                }
            }

            _ => {}
        }
    }

    fn handle_dial_event(
        &mut self,
        slot: &str,
        ev_type: &str,
        delta: i32,
        norm_x: Option<f64>,
        norm_y: Option<f64>,
        emitter: &HostEmitter,
    ) {
        let st = self.discord.state.read().unwrap().clone();
        if !st.is_online() {
            return;
        }
        let Some(inst_ro) = self.slots.get(slot).cloned() else {
            return;
        };
        let stem = action_stem(&inst_ro.action_id);

        match stem {
            "MuteAction" => match ev_type {
                "turn" | "rotate" => {
                    let step = inst_ro.step_size() as f64;
                    let next = (st.input_volume + delta as f64 * step).clamp(0.0, 100.0);
                    self.discord.set_input_volume(next);
                    if let Some(m) = self.slots.get_mut(slot) {
                        if !m.vol_initialized {
                            m.display_vol = st.input_volume as f32;
                            m.vol_initialized = true;
                        }
                    }
                    self.render_and_emit_slot(slot, emitter, false);
                }
                "press" | "down" => {
                    let next = !st.mute;
                    self.discord.set_voice_mute(next);
                    if let Some(m) = self.slots.get_mut(slot) {
                        m.trigger_effect(AnimKind::Flash, if next { DISCORD_RED } else { DISCORD_GREEN });
                    }
                    self.render_and_emit_slot(slot, emitter, false);
                }
                "tap" => {
                    let nx = norm_x.unwrap_or(0.5);
                    let ny = norm_y.unwrap_or(0.5);
                    if nx > 0.34 && (0.36..=0.72).contains(&ny) {
                        let frac = ((nx - 0.37) / 0.57).clamp(0.0, 1.0);
                        let target = (frac * 100.0).round();
                        self.discord.set_input_volume(target);
                        if let Some(m) = self.slots.get_mut(slot) {
                            m.display_vol = target as f32;
                            m.vol_initialized = true;
                        }
                    } else {
                        let next = !st.mute;
                        self.discord.set_voice_mute(next);
                        if let Some(m) = self.slots.get_mut(slot) {
                            m.trigger_effect(AnimKind::Flash, if next { DISCORD_RED } else { DISCORD_GREEN });
                        }
                    }
                    self.render_and_emit_slot(slot, emitter, false);
                }
                _ => {}
            },

            "DeafenAction" => match ev_type {
                "turn" | "rotate" => {
                    let step = inst_ro.step_size() as f64;
                    let next = (st.output_volume + delta as f64 * step).clamp(0.0, 200.0);
                    self.discord.set_output_volume(next);
                    if let Some(m) = self.slots.get_mut(slot) {
                        if !m.vol_initialized {
                            m.display_vol = st.output_volume as f32;
                            m.vol_initialized = true;
                        }
                    }
                    self.render_and_emit_slot(slot, emitter, false);
                }
                "press" | "down" => {
                    let next = !st.deaf;
                    self.discord.set_voice_deaf(next);
                    if let Some(m) = self.slots.get_mut(slot) {
                        m.trigger_effect(AnimKind::Flash, if next { DISCORD_RED } else { DISCORD_BLURPLE });
                    }
                    self.render_and_emit_slot(slot, emitter, false);
                }
                "tap" => {
                    let nx = norm_x.unwrap_or(0.5);
                    let ny = norm_y.unwrap_or(0.5);
                    if nx > 0.34 && (0.36..=0.72).contains(&ny) {
                        let frac = ((nx - 0.37) / 0.57).clamp(0.0, 1.0);
                        let target = (frac * 200.0).round();
                        self.discord.set_output_volume(target);
                        if let Some(m) = self.slots.get_mut(slot) {
                            m.display_vol = target as f32;
                            m.vol_initialized = true;
                        }
                    } else {
                        let next = !st.deaf;
                        self.discord.set_voice_deaf(next);
                        if let Some(m) = self.slots.get_mut(slot) {
                            m.trigger_effect(AnimKind::Flash, if next { DISCORD_RED } else { DISCORD_BLURPLE });
                        }
                    }
                    self.render_and_emit_slot(slot, emitter, false);
                }
                _ => {}
            },

            "VoiceChannelAction" => {
                let gid = inst_ro.get_str("guild_id", "");
                let chs = st.voice_channels_for_guild(&gid);
                if chs.is_empty() {
                    return;
                }
                match ev_type {
                    "turn" | "rotate" => {
                        if let Some(m) = self.slots.get_mut(slot) {
                            let n = chs.len() as isize;
                            m.voice_dial_cursor =
                                (m.voice_dial_cursor as isize + delta as isize).rem_euclid(n) as usize;
                            m.trigger_effect(AnimKind::Flash, DISCORD_BLURPLE);
                        }
                        self.render_and_emit_slot(slot, emitter, false);
                    }
                    "press" | "down" | "tap" => {
                        let idx = inst_ro.voice_dial_cursor % chs.len();
                        let target = &chs[idx];
                        let leaving =
                            st.active_voice_channel_id.as_deref() == Some(target.id.as_str());
                        if leaving {
                            self.discord.select_voice_channel(None);
                        } else {
                            self.discord.select_voice_channel(Some(target.id.clone()));
                        }
                        if let Some(m) = self.slots.get_mut(slot) {
                            m.trigger_effect(
                                AnimKind::Flash,
                                if leaving { [148, 155, 164, 255] } else { DISCORD_GREEN },
                            );
                        }
                        self.render_and_emit_slot(slot, emitter, false);
                    }
                    _ => {}
                }
            }

            "CallMixerAction" => match ev_type {
                "turn" | "rotate" => {
                    let list = self.filtered_participants(&inst_ro, &st);
                    let target = {
                        let inst = self.slots.get_mut(slot).unwrap();
                        Self::selected_participant(inst, &list).cloned()
                    };
                    if let Some(p) = target {
                        let step = inst_ro.step_size();
                        let next_vol = (p.volume as i32 + delta * step).clamp(0, 200) as u32;
                        self.discord.set_user_voice_settings(&p.user_id, Some(next_vol), None);
                        if let Some(m) = self.slots.get_mut(slot) {
                            if !m.vol_initialized {
                                m.display_vol = p.volume as f32;
                                m.vol_initialized = true;
                            }
                        }
                        self.render_and_emit_slot(slot, emitter, false);
                    }
                }
                "press" | "down" => {
                    if let Some(m) = self.slots.get_mut(slot) {
                        m.key_down_at = Some(Instant::now());
                        m.hold_triggered = false;
                    }
                }
                "release" | "up" => {
                    let was_held = self
                        .slots
                        .get_mut(slot)
                        .map(|m| {
                            m.key_down_at = None;
                            let h = m.hold_triggered;
                            m.hold_triggered = false;
                            h
                        })
                        .unwrap_or(false);
                    if !was_held {
                        self.toggle_mixer_mute(slot, emitter);
                    } else {
                        self.render_and_emit_slot(slot, emitter, false);
                    }
                }
                "tap" => {
                    let nx = norm_x.unwrap_or(0.5);
                    let ny = norm_y.unwrap_or(0.5);
                    if nx <= 0.34 {
                        // Left avatar zone: toggle mute
                        self.toggle_mixer_mute(slot, emitter);
                    } else if (0.38..=0.70).contains(&ny) {
                        // Volume bar touch zone: jump volume directly 0–200%
                        let list = self.filtered_participants(&inst_ro, &st);
                        let target = {
                            let inst = self.slots.get_mut(slot).unwrap();
                            Self::selected_participant(inst, &list).cloned()
                        };
                        if let Some(p) = target {
                            let frac = ((nx - 0.37) / 0.57).clamp(0.0, 1.0);
                            let next_vol = (frac * 200.0).round() as u32;
                            self.discord.set_user_voice_settings(&p.user_id, Some(next_vol), None);
                            if let Some(m) = self.slots.get_mut(slot) {
                                m.display_vol = next_vol as f32;
                                m.vol_initialized = true;
                            }
                            self.render_and_emit_slot(slot, emitter, false);
                        }
                    } else {
                        // Right / header / bottom zone: cycle speaker
                        self.cycle_mixer_speaker(slot, 1, emitter);
                    }
                }
                "swipe_left" | "drag_left" => {
                    self.cycle_mixer_speaker(slot, 1, emitter);
                }
                "swipe_right" | "drag_right" => {
                    self.cycle_mixer_speaker(slot, -1, emitter);
                }
                _ => {}
            },

            _ => {}
        }
    }

    fn toggle_mixer_mute(&mut self, slot: &str, emitter: &HostEmitter) {
        let st = self.discord.state.read().unwrap().clone();
        let Some(inst_ro) = self.slots.get(slot).cloned() else {
            return;
        };
        let list = self.filtered_participants(&inst_ro, &st);
        let target = {
            let inst = self.slots.get_mut(slot).unwrap();
            Self::selected_participant(inst, &list).cloned()
        };
        if let Some(p) = target {
            let next_mute = !p.mute;
            self.discord.set_user_voice_settings(&p.user_id, None, Some(next_mute));
            if let Some(m) = self.slots.get_mut(slot) {
                m.trigger_effect(
                    AnimKind::Flash,
                    if next_mute { DISCORD_RED } else { DISCORD_GREEN },
                );
            }
            self.render_and_emit_slot(slot, emitter, false);
        }
    }

    fn cycle_mixer_speaker(&mut self, slot: &str, step: isize, emitter: &HostEmitter) {
        let st = self.discord.state.read().unwrap().clone();
        let Some(inst_ro) = self.slots.get(slot).cloned() else {
            return;
        };
        let list = self.filtered_participants(&inst_ro, &st);
        if list.is_empty() {
            return;
        }
        if let Some(m) = self.slots.get_mut(slot) {
            let n = list.len() as isize;
            m.mixer_cursor = (m.mixer_cursor as isize + step).rem_euclid(n) as usize;
            let next = &list[m.mixer_cursor];
            m.mixer_pinned_uid = Some(next.user_id.clone());
            m.display_vol = next.volume as f32;
            m.vol_initialized = true;
            m.trigger_effect(AnimKind::Flash, DISCORD_BLURPLE);
        }
        self.render_and_emit_slot(slot, emitter, false);
    }

    fn execute_hold_action(&mut self, slot: &str, emitter: &HostEmitter) {
        let Some(inst_ro) = self.slots.get(slot).cloned() else {
            return;
        };
        if let Some(m) = self.slots.get_mut(slot) {
            m.hold_triggered = true;
            m.key_down_at = None;
        }
        match action_stem(&inst_ro.action_id) {
            "NotificationAction" => {
                self.discord.clear_all_notifications();
                for inst in self.slots.values_mut() {
                    if action_stem(&inst.action_id) == "NotificationAction" {
                        inst.notif_cursor = 0;
                        inst.set_transient_label("Cleared", 1.2);
                        inst.trigger_clip(ClipPlayback::notification_clear());
                    }
                }
                self.render_all_slots(emitter, false);
            }
            "CallMixerAction" => {
                let st = self.discord.state.read().unwrap().clone();
                let list = self.filtered_participants(&inst_ro, &st);
                let target = {
                    let inst = self.slots.get_mut(slot).unwrap();
                    Self::selected_participant(inst, &list).cloned()
                };
                if let Some(p) = target {
                    self.discord.set_user_voice_settings(&p.user_id, Some(100), None);
                    if let Some(m) = self.slots.get_mut(slot) {
                        m.trigger_effect(AnimKind::Flash, DISCORD_BLURPLE);
                    }
                    self.render_and_emit_slot(slot, emitter, false);
                }
            }
            _ => {}
        }
    }

    fn apply_config_change(&mut self, cmd: &BridgeCommand, emitter: &HostEmitter) {
        let Some(slot) = cmd.slot.as_deref() else {
            return;
        };
        let Some(idx) = cmd.index else {
            return;
        };
        let st = self.discord.state.read().unwrap().clone();
        let Some(inst) = self.slots.get_mut(slot) else {
            return;
        };
        let stem = action_stem(&inst.action_id).to_string();

        match stem.as_str() {
            "MuteAction" | "DeafenAction" => {
                if idx == 0 {
                    if let Some(sel) = cmd.selected {
                        if let Some(val) = STEP_OPTIONS.get(sel) {
                            inst.settings.insert("step_size".into(), json!(val));
                        }
                    }
                }
            }

            "PushToTalkAction" => {
                if idx == 0 {
                    if let Some(act) = cmd.active {
                        inst.settings.insert("mute_on_connect".into(), json!(act));
                    }
                }
            }

            "ScreenShareAction" => {
                if idx == 2 {
                    if let Some(ref txt) = cmd.text {
                        inst.settings.insert("hotkey".into(), json!(txt.trim()));
                    }
                }
            }

            "SoundboardAction" => match idx {
                0 => {
                    if let Some(sel) = cmd.selected {
                        let (gid, gname) = resolve_guild_selection(&st, sel);
                        inst.settings.insert("guild_id".into(), json!(gid));
                        inst.settings.insert("guild_name".into(), json!(gname));
                        inst.settings.insert("sound_id".into(), json!(""));
                        inst.settings.insert("sound_name".into(), json!(""));
                        if !gid.is_empty() {
                            self.discord.fetch_guild_sounds(&gid);
                        }
                    }
                }
                1 => {
                    if let Some(sel) = cmd.selected {
                        let gid = inst.get_str("guild_id", "");
                        if sel == 0 {
                            inst.settings.insert("sound_id".into(), json!(""));
                            inst.settings.insert("sound_name".into(), json!(""));
                        } else if let Some(sounds) = st.guild_sounds.get(&gid) {
                            if let Some(s) = sounds.get(sel - 1) {
                                inst.settings.insert("sound_id".into(), json!(s.sound_id));
                                inst.settings.insert("sound_name".into(), json!(s.name));
                            }
                        }
                    }
                }
                _ => {}
            },

            "VoiceChannelAction" => match idx {
                0 => {
                    if let Some(sel) = cmd.selected {
                        let (gid, gname) = resolve_guild_selection(&st, sel);
                        inst.settings.insert("guild_id".into(), json!(gid));
                        inst.settings.insert("guild_name".into(), json!(gname));
                        inst.settings.insert("channel_id".into(), json!(""));
                        inst.settings.insert("channel_name".into(), json!(""));
                        inst.voice_dial_cursor = 0;
                        if !gid.is_empty() {
                            self.discord.fetch_guild_channels(&gid);
                        }
                    }
                }
                1 => {
                    if let Some(sel) = cmd.selected {
                        let gid = inst.get_str("guild_id", "");
                        if sel == 0 {
                            inst.settings.insert("channel_id".into(), json!(""));
                            inst.settings.insert("channel_name".into(), json!(""));
                        } else {
                            let chs = st.voice_channels_for_guild(&gid);
                            if let Some(c) = chs.get(sel - 1) {
                                inst.settings.insert("channel_id".into(), json!(c.id));
                                inst.settings.insert("channel_name".into(), json!(c.name));
                            }
                        }
                    }
                }
                2 => {
                    if let Some(act) = cmd.active {
                        inst.settings.insert("use_server_icon".into(), json!(act));
                    }
                }
                _ => {}
            },

            "TextChannelAction" => match idx {
                0 => {
                    if let Some(sel) = cmd.selected {
                        let (gid, gname) = resolve_guild_selection(&st, sel);
                        inst.settings.insert("guild_id".into(), json!(gid));
                        inst.settings.insert("guild_name".into(), json!(gname));
                        inst.settings.insert("channel_id".into(), json!(""));
                        inst.settings.insert("channel_name".into(), json!(""));
                        if !gid.is_empty() {
                            self.discord.fetch_guild_channels(&gid);
                        }
                    }
                }
                1 => {
                    if let Some(sel) = cmd.selected {
                        let gid = inst.get_str("guild_id", "");
                        if sel == 0 {
                            inst.settings.insert("channel_id".into(), json!(""));
                            inst.settings.insert("channel_name".into(), json!(""));
                        } else {
                            let chs = st.text_channels_for_guild(&gid);
                            if let Some(c) = chs.get(sel - 1) {
                                inst.settings.insert("channel_id".into(), json!(c.id));
                                inst.settings.insert("channel_name".into(), json!(c.name));
                            }
                        }
                    }
                }
                2 => {
                    if let Some(act) = cmd.active {
                        inst.settings.insert("use_server_icon".into(), json!(act));
                    }
                }
                _ => {}
            },

            "ServerStatusAction" => match idx {
                0 => {
                    if let Some(sel) = cmd.selected {
                        let (gid, gname) = resolve_guild_selection(&st, sel);
                        inst.settings.insert("guild_id".into(), json!(gid));
                        inst.settings.insert("guild_name".into(), json!(gname));
                        if !gid.is_empty() {
                            self.discord.fetch_guild_stats(&gid);
                        }
                    }
                }
                1 => {
                    if let Some(act) = cmd.active {
                        inst.settings.insert("use_server_icon".into(), json!(act));
                    }
                }
                2 => {
                    if let Some(act) = cmd.active {
                        inst.settings
                            .insert("count_unread_channels".into(), json!(act));
                    }
                }
                _ => {}
            },

            "CallMixerAction" => match idx {
                0 => {
                    if let Some(sel) = cmd.selected {
                        let (gid, gname) = resolve_guild_selection(&st, sel);
                        inst.settings.insert("guild_id".into(), json!(gid));
                        inst.settings.insert("guild_name".into(), json!(gname));
                        inst.settings.insert("channel_id".into(), json!(""));
                        inst.settings.insert("channel_name".into(), json!(""));
                        if !gid.is_empty() {
                            self.discord.fetch_guild_channels(&gid);
                        }
                    }
                }
                1 => {
                    if let Some(sel) = cmd.selected {
                        let gid = inst.get_str("guild_id", "");
                        if sel == 0 {
                            inst.settings.insert("channel_id".into(), json!(""));
                            inst.settings.insert("channel_name".into(), json!(""));
                        } else {
                            let chs = st.voice_channels_for_guild(&gid);
                            if let Some(c) = chs.get(sel - 1) {
                                inst.settings.insert("channel_id".into(), json!(c.id));
                                inst.settings.insert("channel_name".into(), json!(c.name));
                            }
                        }
                    }
                }
                2 => {
                    if let Some(sel) = cmd.selected {
                        if let Some(val) = STEP_OPTIONS.get(sel) {
                            inst.settings.insert("step_size".into(), json!(val));
                        }
                    }
                }
                3 => {
                    if let Some(act) = cmd.active {
                        inst.settings.insert("include_bots".into(), json!(act));
                    }
                }
                _ => {}
            },

            _ => {}
        }

        let updated = self.slots[slot].settings.clone();
        emitter.set_settings(slot, updated);
        let rows = self.build_action_config_rows(slot, &self.slots[slot]);
        emitter.emit(&BridgeEvent::ActionConfigRows {
            slot: slot.to_string(),
            rows,
        });
        self.render_and_emit_slot(slot, emitter, true);
    }

    /// Event-driven animation tick:
    /// Strictly renders ONLY slots that have an active one-shot animation, active physical hold,
    /// active dial volume lerp, or expiring transient label. Completely 0 FPS when idle!
    fn animation_tick(&mut self, dt: f32, emitter: &HostEmitter) {
        let st = self.discord.state.read().unwrap().clone();
        let slot_keys: Vec<String> = self.slots.keys().cloned().collect();
        let mut hold_fires: Vec<String> = Vec::new();
        let mut to_render: Vec<String> = Vec::new();

        for slot in slot_keys {
            let target_vol = self.target_dial_volume(&slot, &st);
            let Some(inst) = self.slots.get_mut(&slot) else {
                continue;
            };

            let mut needs_frame = false;

            // 1. Hold-progress check (ONLY while physically held)
            if let Some(down_at) = inst.key_down_at {
                if !inst.hold_triggered {
                    if down_at.elapsed().as_secs_f32() >= HOLD_THRESHOLD_SECS {
                        hold_fires.push(slot.clone());
                    } else {
                        needs_frame = true;
                    }
                }
            }

            // 2. Bespoke one-shot GIF clip playback (strictly terminates to None -> 0 FPS!)
            if let Some(mut cp) = inst.clip.take() {
                if cp.step(dt) {
                    inst.clip = Some(cp);
                }
                needs_frame = true;
            }

            // 3. Fallback one-shot effect decay (strictly terminates to None -> 0 FPS!)
            if let Some(mut eff) = inst.effect {
                if eff.step(dt) {
                    inst.effect = Some(eff);
                } else {
                    inst.effect = None;
                }
                needs_frame = true;
            }

            // 3. Smooth dial volume bar settle (snaps cleanly to exact target -> 0 FPS!)
            if let Some(tv) = target_vol {
                if !inst.vol_initialized {
                    inst.display_vol = tv;
                    inst.vol_initialized = true;
                } else if (inst.display_vol - tv).abs() > 0.25 {
                    let alpha = (dt * 18.0).clamp(0.1, 1.0);
                    inst.display_vol += (tv - inst.display_vol) * alpha;
                    if (inst.display_vol - tv).abs() <= 0.25 {
                        inst.display_vol = tv;
                    }
                    needs_frame = true;
                }
            }

            // 4. Transient status label expiration (e.g. "Cleared" / "Join Voice First")
            if let Some(until) = inst.transient_until {
                if Instant::now() >= until {
                    inst.transient_label = None;
                    inst.transient_until = None;
                    needs_frame = true;
                }
            }

            if needs_frame {
                to_render.push(slot);
            }
        }

        for slot in hold_fires {
            self.execute_hold_action(&slot, emitter);
        }

        let mut seen = HashSet::new();
        for slot in to_render {
            if seen.insert(slot.clone()) {
                self.render_and_emit_slot(&slot, emitter, false);
            }
        }
    }

    fn has_any_animating_slot(&mut self) -> bool {
        let st = self.discord.state.read().unwrap().clone();
        let keys: Vec<String> = self.slots.keys().cloned().collect();
        for k in keys {
            let tv = self.target_dial_volume(&k, &st);
            if let Some(inst) = self.slots.get(&k) {
                if inst.is_animating(tv) {
                    return true;
                }
            }
        }
        false
    }
}

fn build_guild_dropdown(
    st: &DiscordState,
    saved_gid: &str,
    saved_gname: &str,
    first_label: &str,
) -> (Vec<String>, usize) {
    if !st.is_online() {
        return (vec!["Discord disconnected / unauthorized".into()], 0);
    }
    let mut opts = vec![first_label.to_string()];
    let mut sel = 0usize;
    for (i, g) in st.guilds.iter().enumerate() {
        opts.push(g.name.clone());
        if g.id == saved_gid {
            sel = i + 1;
        }
    }
    if sel == 0 && !saved_gid.is_empty() && !saved_gname.is_empty() {
        opts.push(saved_gname.to_string());
        sel = opts.len() - 1;
    }
    (opts, sel)
}

fn render_two_state_preview_pixmap(
    bank: &AssetBank,
    action_id: &str,
    st: &DiscordState,
    state_idx: usize,
    custom_guild_icon: Option<&Path>,
) -> Pixmap {
    let online = st.is_online();
    let on = state_idx == 1;
    match action_stem(action_id) {
        "MuteAction" => {
            if !online {
                render_animated_or_static_key(bank, "mute_disconnected.png", None, None, None, None, 0.0)
            } else {
                render_animated_or_static_key(
                    bank,
                    if on { "mute.png" } else { "unmute.png" },
                    Some((AnimClip::Mute, if on { 40 } else { 0 })),
                    None,
                    None,
                    None,
                    0.0,
                )
            }
        }
        "DeafenAction" => {
            if !online {
                render_animated_or_static_key(bank, "deafen_disconnected.png", None, None, None, None, 0.0)
            } else {
                render_animated_or_static_key(
                    bank,
                    if on { "deafen.png" } else { "undeafen.png" },
                    Some((AnimClip::Deafen, if on { 40 } else { 0 })),
                    None,
                    None,
                    None,
                    0.0,
                )
            }
        }
        "PushToTalkAction" => {
            if !online {
                render_animated_or_static_key(bank, "push_to_talk_disconnected.png", None, None, None, None, 0.0)
            } else {
                render_animated_or_static_key(
                    bank,
                    if on { "push_to_talk_talking.png" } else { "push_to_talk.png" },
                    Some((AnimClip::PushToTalk, if on { 33 } else { 0 })),
                    None,
                    None,
                    None,
                    0.0,
                )
            }
        }
        "InputModeAction" => {
            if !online {
                let file = if st.input_mode == "VOICE_ACTIVITY" {
                    "input_voice_activity_disconnected.png"
                } else {
                    "input_push_to_talk_disconnected.png"
                };
                render_animated_or_static_key(bank, file, None, None, None, None, 0.0)
            } else {
                render_animated_or_static_key(
                    bank,
                    if on { "input_push_to_talk.png" } else { "input_voice_activity.png" },
                    Some((AnimClip::InputMode, if on { 42 } else { 0 })),
                    None,
                    None,
                    None,
                    0.0,
                )
            }
        }
        "VideoAction" => {
            if !online {
                render_animated_or_static_key(bank, "camera_disconnected.png", None, None, None, None, 0.0)
            } else {
                render_animated_or_static_key(
                    bank,
                    if on { "camera_on.png" } else { "camera_off.png" },
                    None,
                    None,
                    None,
                    None,
                    0.0,
                )
            }
        }
        "ScreenShareAction" => {
            if !online {
                render_animated_or_static_key(bank, "screenshare_disconnected.png", None, None, None, None, 0.0)
            } else {
                render_animated_or_static_key(
                    bank,
                    if on { "screenshare_active.png" } else { "screenshare.png" },
                    None,
                    None,
                    None,
                    None,
                    0.0,
                )
            }
        }
        "VoiceChannelAction" => {
            if !online {
                render_animated_or_static_key(bank, "voice_channel_disconnected.png", None, None, None, None, 0.0)
            } else {
                render_animated_or_static_key(
                    bank,
                    if on { "voice_channel_active.png" } else { "voice_channel.png" },
                    if on { None } else { Some((AnimClip::VoiceChannel, 0)) },
                    if on { None } else { custom_guild_icon },
                    None,
                    None,
                    0.0,
                )
            }
        }
        _ => Pixmap::new(144, 144).unwrap(),
    }
}

fn resolve_guild_selection(st: &DiscordState, sel: usize) -> (String, String) {
    if sel == 0 {
        return (String::new(), String::new());
    }
    if let Some(g) = st.guilds.get(sel - 1) {
        (g.id.clone(), g.name.clone())
    } else {
        (String::new(), String::new())
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && args[1] == "--generate-assets" {
        if let Err(e) = generate_store_assets(Path::new(&args[2])) {
            eprintln!("Failed to generate Discord store assets: {e}");
            std::process::exit(1);
        }
        return;
    }

    let data_dir = std::env::var("BALLISTA_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/ballista-discord-data"));
    let cache_dir = std::env::var("BALLISTA_CACHE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/ballista-discord-cache"));
    let initial_plugin_dir = std::env::var("BALLISTA_PLUGIN_DIR").ok().map(PathBuf::from);

    let config = load_config(&data_dir);
    let (notif_tx, mut notif_rx) = mpsc::unbounded_channel::<DiscordNotification>();
    let discord = DiscordClient::start(config, data_dir.clone(), cache_dir.clone(), notif_tx);

    let emitter = HostEmitter::new();
    let anim_notify = Arc::new(Notify::new());
    let state = Arc::new(Mutex::new(PluginState {
        plugin_dir: initial_plugin_dir.clone(),
        data_dir,
        cache_dir,
        assets: AssetBank::new(initial_plugin_dir.as_deref()),
        discord,
        slots: HashMap::new(),
        anim_notify: anim_notify.clone(),
    }));

    // 1. Background Discord IPC notification handler
    {
        let st_n = state.clone();
        let em_n = emitter.clone();
        tokio::spawn(async move {
            while let Some(note) = notif_rx.recv().await {
                let mut st = st_n.lock().await;
                match note {
                    DiscordNotification::ConnectionChanged(online) => {
                        if online {
                            let instances: Vec<SlotInstance> = st.slots.values().cloned().collect();
                            for inst in &instances {
                                st.hydrate_slot_resources(inst);
                            }
                        } else {
                            for inst in st.slots.values_mut() {
                                inst.clip = None;
                                inst.ptt_talking = false;
                                inst.key_down_at = None;
                                inst.hold_triggered = false;
                            }
                        }
                        st.render_all_slots(&em_n, true);
                        st.emit_all_config_rows(&em_n);
                    }
                    DiscordNotification::VoiceSettingsChanged {
                        mute_changed,
                        deaf_changed,
                        mode_changed,
                    } => {
                        let dstate = st.discord.state.read().unwrap().clone();
                        for (slot, inst) in st.slots.iter_mut() {
                            match action_stem(&inst.action_id) {
                                "MuteAction" if mute_changed => {
                                    if is_dial_slot(slot) {
                                        inst.trigger_effect(
                                            AnimKind::Flash,
                                            if dstate.mute { DISCORD_RED } else { DISCORD_GREEN },
                                        );
                                    } else {
                                        inst.trigger_clip(if dstate.mute {
                                            ClipPlayback::mute_on()
                                        } else {
                                            ClipPlayback::mute_off()
                                        });
                                    }
                                }
                                "DeafenAction" if deaf_changed => {
                                    if is_dial_slot(slot) {
                                        inst.trigger_effect(
                                            AnimKind::Flash,
                                            if dstate.deaf { DISCORD_RED } else { DISCORD_BLURPLE },
                                        );
                                    } else {
                                        inst.trigger_clip(if dstate.deaf {
                                            ClipPlayback::deafen_on()
                                        } else {
                                            ClipPlayback::deafen_off()
                                        });
                                    }
                                }
                                "InputModeAction" if mode_changed => {
                                    let is_ptt = dstate.input_mode == "PUSH_TO_TALK";
                                    inst.trigger_clip(if is_ptt {
                                        ClipPlayback::input_to_ptt()
                                    } else {
                                        ClipPlayback::input_to_va()
                                    });
                                }
                                _ => {}
                            }
                        }
                        st.render_all_slots(&em_n, false);
                        em_n.emit(&BridgeEvent::PluginSettingsRows {
                            plugin_id: PLUGIN_ID.to_string(),
                            rows: st.build_plugin_settings_rows(),
                        });
                    }
                    DiscordNotification::MediaStreamChanged {
                        video_changed,
                        screen_share_changed,
                    } => {
                        let dstate = st.discord.state.read().unwrap().clone();
                        for inst in st.slots.values_mut() {
                            match action_stem(&inst.action_id) {
                                "VideoAction" if video_changed => {
                                    inst.trigger_effect(
                                        AnimKind::Flash,
                                        if dstate.video_enabled { DISCORD_GREEN } else { DISCORD_BLURPLE },
                                    );
                                }
                                "ScreenShareAction" if screen_share_changed => {
                                    inst.trigger_effect(
                                        AnimKind::Flash,
                                        if dstate.screen_sharing { DISCORD_GREEN } else { DISCORD_BLURPLE },
                                    );
                                }
                                _ => {}
                            }
                        }
                        st.render_all_slots(&em_n, false);
                    }
                    DiscordNotification::VoiceChannelChanged => {
                        let dstate = st.discord.state.read().unwrap().clone();
                        for (slot, inst) in st.slots.iter_mut() {
                            if action_stem(&inst.action_id) == "VoiceChannelAction" {
                                let cid = inst.get_str("channel_id", "");
                                let active = !cid.is_empty()
                                    && dstate.active_voice_channel_id.as_deref() == Some(cid.as_str());
                                let next_state = usize::from(active);
                                let state_changed =
                                    inst.last_emitted_state.is_some_and(|prev| prev != next_state);
                                if is_dial_slot(slot) {
                                    inst.trigger_effect(
                                        AnimKind::Flash,
                                        if active { DISCORD_GREEN } else { [148, 155, 164, 255] },
                                    );
                                } else if state_changed {
                                    inst.trigger_clip(if active {
                                        ClipPlayback::voice_join()
                                    } else {
                                        ClipPlayback::voice_leave()
                                    });
                                    inst.trigger_effect(
                                        AnimKind::Flash,
                                        if active { DISCORD_GREEN } else { [148, 155, 164, 255] },
                                    );
                                }
                            }
                        }
                        st.render_all_slots(&em_n, false);
                    }
                    DiscordNotification::ParticipantsChanged
                    | DiscordNotification::SpeakingChanged
                    | DiscordNotification::ServerStatsChanged => {
                        st.render_all_slots(&em_n, false);
                    }
                    DiscordNotification::AssetReady => {
                        // Re-render any slot whose newly cached guild icon / avatar / emoji just landed,
                        // persisting resting media too so both live frames and inspector previews update.
                        let dstate = st.discord.state.read().unwrap().clone();
                        let keys: Vec<String> = st.slots.keys().cloned().collect();
                        for slot in keys {
                            let Some(inst) = st.slots.get(&slot).cloned() else {
                                continue;
                            };
                            let sig = st.slot_state_signature(&slot, &inst, &dstate);
                            if sig != inst.last_static_sig || !inst.resting_sent {
                                if let Some(m) = st.slots.get_mut(&slot) {
                                    m.last_static_sig = sig;
                                }
                                st.render_and_emit_slot(&slot, &em_n, true);
                            }
                        }
                    }
                    DiscordNotification::NotificationReceived => {
                        for inst in st.slots.values_mut() {
                            if action_stem(&inst.action_id) == "NotificationAction" {
                                inst.trigger_clip(ClipPlayback::notification_ring());
                                inst.trigger_effect(AnimKind::Flash, DISCORD_RED);
                            }
                        }
                        st.render_all_slots(&em_n, false);
                    }
                    DiscordNotification::NotificationsUpdated => {
                        let total = st.discord.state.read().unwrap().total_unread_notifications();
                        if total == 0 {
                            for inst in st.slots.values_mut() {
                                if action_stem(&inst.action_id) == "NotificationAction" {
                                    inst.notif_cursor = 0;
                                }
                            }
                        }
                        st.render_all_slots(&em_n, false);
                    }
                    DiscordNotification::ListsChanged => {
                        let (online, has_guilds) = {
                            let ds = st.discord.state.read().unwrap();
                            (ds.is_online(), !ds.guilds.is_empty())
                        };
                        if online && has_guilds {
                            let instances: Vec<SlotInstance> = st.slots.values().cloned().collect();
                            for inst in &instances {
                                match action_stem(&inst.action_id) {
                                    "ServerStatusAction" => {
                                        let gid = inst.get_str("guild_id", "");
                                        let needs_stats = !gid.is_empty()
                                            && !st
                                                .discord
                                                .state
                                                .read()
                                                .unwrap()
                                                .server_online
                                                .get(&gid)
                                                .is_some_and(|&n| n > 0);
                                        if needs_stats {
                                            st.discord.fetch_guild_stats(&gid);
                                        }
                                    }
                                    "VoiceChannelAction"
                                    | "TextChannelAction"
                                    | "CallMixerAction"
                                    | "SoundboardAction" => {
                                        st.hydrate_slot_resources(inst);
                                    }
                                    _ => {}
                                }
                            }
                        }
                        st.emit_all_config_rows(&em_n);
                        st.render_all_slots(&em_n, false);
                    }
                    DiscordNotification::AuthStatusChanged { toast } => {
                        em_n.emit(&BridgeEvent::PluginSettingsRows {
                            plugin_id: PLUGIN_ID.to_string(),
                            rows: st.build_plugin_settings_rows(),
                        });
                        if let Some((title, body)) = toast {
                            em_n.notify(&title, &body);
                        }
                    }
                    DiscordNotification::SoundboardFeedback { slot, ok, label } => {
                        if let Some(inst) = st.slots.get_mut(&slot) {
                            if let Some(lbl) = label {
                                inst.set_transient_label(lbl, 2.0);
                            }
                            if ok {
                                inst.trigger_clip(ClipPlayback::soundboard_blast());
                                inst.trigger_effect(AnimKind::SoundRipple, DISCORD_GREEN);
                            }
                        }
                        st.render_and_emit_slot(&slot, &em_n, false);
                    }
                    DiscordNotification::ActionFeedback { slot, label } => {
                        if let Some(inst) = st.slots.get_mut(&slot) {
                            inst.set_transient_label(label, 2.0);
                            inst.trigger_effect(AnimKind::Flash, DISCORD_RED);
                        }
                        st.render_and_emit_slot(&slot, &em_n, false);
                    }
                }
                st.wake_animator();
            }
        });
    }

    // 2. Strictly event-driven 20 FPS one-shot animation ticker:
    //    Parks completely on `Notify` (0.0 wakeups/s, 0% CPU!) while idle, and ONLY runs
    //    a 50ms (20 FPS) tick loop while a one-shot clip, effect, hold-ring, or dial lerp is active.
    {
        let st_a = state.clone();
        let em_a = emitter.clone();
        let notify_a = anim_notify.clone();
        tokio::spawn(async move {
            loop {
                {
                    let mut st = st_a.lock().await;
                    if !st.has_any_animating_slot() {
                        drop(st);
                        notify_a.notified().await;
                        continue;
                    }
                }
                let mut last = Instant::now();
                loop {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    let now = Instant::now();
                    let dt = now.duration_since(last).as_secs_f32().min(0.1);
                    last = now;
                    let mut st = st_a.lock().await;
                    if st.has_any_animating_slot() {
                        st.animation_tick(dt, &em_a);
                    } else {
                        break;
                    }
                }
            }
        });
    }

    // 3. Periodic 5s Notification avatar cycler (ONLY fires when >1 unread notification exists!)
    {
        let st_c = state.clone();
        let em_c = emitter.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let mut st = st_c.lock().await;
                let (online, notif_len) = {
                    let ds = st.discord.state.read().unwrap();
                    (ds.is_online(), ds.unread_notifications.len())
                };
                if online && notif_len > 1 {
                    let mut touched = Vec::new();
                    for (slot, inst) in st.slots.iter_mut() {
                        if action_stem(&inst.action_id) == "NotificationAction" {
                            inst.notif_cursor = (inst.notif_cursor + 1) % notif_len;
                            touched.push(slot.clone());
                        }
                    }
                    for slot in touched {
                        st.render_and_emit_slot(&slot, &em_c, false);
                    }
                }
            }
        });
    }

    // 4. Periodic 4s Call Mixer voice-state sync (ONLY when a CallMixer slot is active & online!)
    {
        let st_m = state.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(4)).await;
                let st = st_m.lock().await;
                let online = st.discord.state.read().unwrap().is_online();
                let has_mixer = st
                    .slots
                    .values()
                    .any(|s| action_stem(&s.action_id) == "CallMixerAction");
                if online && has_mixer {
                    st.discord.refresh_selected_voice_channel();
                }
            }
        });
    }

    // 4b. Periodic 45s Server Status stats sync (ONLY for guilds actively placed on ServerStatusAction!)
    {
        let st_s = state.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(45)).await;
                let st = st_s.lock().await;
                let online = st.discord.state.read().unwrap().is_online();
                if !online {
                    continue;
                }
                let mut guilds_to_refresh = HashSet::new();
                for inst in st.slots.values() {
                    if action_stem(&inst.action_id) == "ServerStatusAction" {
                        let gid = inst.get_str("guild_id", "");
                        if !gid.is_empty() {
                            guilds_to_refresh.insert(gid);
                        }
                    }
                }
                for gid in guilds_to_refresh {
                    st.discord.fetch_guild_stats(&gid);
                }
            }
        });
    }

    // 5. Main Ballista JSONL stdin command loop
    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(cmd) = serde_json::from_str::<BridgeCommand>(trimmed) else {
            continue;
        };

        let mut st = state.lock().await;
        match cmd.cmd.as_str() {
            "init_plugin" => {
                if let Some(ref p) = cmd.plugin_path {
                    if !p.is_empty() {
                        let pb = PathBuf::from(p);
                        st.assets.set_plugin_dir(&pb);
                        st.plugin_dir = Some(pb);
                    }
                }
                let actions = PluginState::build_action_metas();
                emitter.emit(&BridgeEvent::PluginInitialized {
                    plugin_id: PLUGIN_ID.to_string(),
                    plugin_name: PLUGIN_NAME.to_string(),
                    has_settings: true,
                    selector_icon_path: st.selector_icon_path(),
                    selector_icon_name: "user-available-symbolic".to_string(),
                    actions,
                });
                emitter.emit(&BridgeEvent::PluginSettingsRows {
                    plugin_id: PLUGIN_ID.to_string(),
                    rows: st.build_plugin_settings_rows(),
                });
            }

            "create_action" => {
                if let (Some(slot), Some(action_id)) = (cmd.slot.clone(), cmd.action_id.clone()) {
                    let settings = cmd.settings.unwrap_or_default();
                    let inst = SlotInstance::new(action_id, settings);
                    st.hydrate_slot_resources(&inst);
                    st.slots.insert(slot.clone(), inst);
                    let rows = st.build_action_config_rows(&slot, &st.slots[&slot]);
                    emitter.emit(&BridgeEvent::ActionConfigRows {
                        slot: slot.clone(),
                        rows,
                    });
                    st.render_and_emit_slot(&slot, &emitter, true);
                }
            }

            "destroy_action" => {
                if let Some(slot) = cmd.slot.as_deref() {
                    st.slots.remove(slot);
                }
            }

            "clear_all_actions" => {
                st.slots.clear();
            }

            "clear_device_actions" => {
                if let Some(dkey) = cmd.slot.as_deref() {
                    let prefix = format!("{dkey}::");
                    st.slots.retain(|k, _| !k.starts_with(&prefix));
                }
            }

            "update_action_settings" => {
                if let (Some(slot), Some(settings)) = (cmd.slot.as_deref(), cmd.settings) {
                    if let Some(inst) = st.slots.get_mut(slot) {
                        inst.settings = settings;
                    }
                    if let Some(inst) = st.slots.get(slot).cloned() {
                        st.hydrate_slot_resources(&inst);
                    }
                    st.render_and_emit_slot(slot, &emitter, true);
                }
            }

            "get_action_config_rows" => {
                if let Some(slot) = cmd.slot.as_deref() {
                    if let Some(inst) = st.slots.get(slot).cloned() {
                        st.hydrate_slot_resources(&inst);
                        let online = st.discord.state.read().unwrap().is_online();
                        let guilds_empty = st.discord.state.read().unwrap().guilds.is_empty();
                        if online && guilds_empty {
                            st.discord.refresh_guilds();
                        }
                        let rows = st.build_action_config_rows(slot, &inst);
                        emitter.emit(&BridgeEvent::ActionConfigRows {
                            slot: slot.to_string(),
                            rows,
                        });
                    }
                }
            }

            "set_action_config_row" => {
                st.apply_config_change(&cmd, &emitter);
            }

            "get_plugin_settings_rows" => {
                emitter.emit(&BridgeEvent::PluginSettingsRows {
                    plugin_id: PLUGIN_ID.to_string(),
                    rows: st.build_plugin_settings_rows(),
                });
            }

            "set_plugin_settings_row" => {
                if let Some(idx) = cmd.index {
                    let mut cfg = st.discord.config_snapshot();
                    let mut reconnect_now = false;
                    let mut refresh_rows = false;
                    match idx {
                        0 => {
                            if let Some(sel) = cmd.selected {
                                let next_mode = ClientMode::from_index(sel);
                                if cfg.client_mode != next_mode {
                                    cfg.client_mode = next_mode;
                                    reconnect_now = true;
                                    refresh_rows = true;
                                }
                            }
                        }
                        1 => {
                            if let Some(t) = cmd.text {
                                cfg.client_id = t.trim().to_string();
                            }
                        }
                        2 => {
                            if let Some(t) = cmd.text {
                                cfg.client_secret = t.trim().to_string();
                            }
                        }
                        3 => {
                            if let Some(t) = cmd.text {
                                let trimmed = t.trim();
                                cfg.redirect_uri = if trimmed.is_empty() {
                                    "http://localhost:9000".to_string()
                                } else {
                                    trimmed.to_string()
                                };
                            }
                        }
                        6 => {
                            if let Some(v) = cmd.value {
                                let port = (v.round() as i64).clamp(1024, 65535) as u16;
                                if cfg.cdp_port != port {
                                    cfg.cdp_port = port;
                                    reconnect_now = true;
                                    refresh_rows = true;
                                }
                            }
                        }
                        9 => {
                            if let Some(v) = cmd.value {
                                let port = (v.round() as i64).clamp(1024, 65535) as u16;
                                if cfg.ws_bridge_port != port {
                                    cfg.ws_bridge_port = port;
                                    reconnect_now = true;
                                    refresh_rows = true;
                                }
                            }
                        }
                        10 => {
                            if let Some(t) = cmd.text {
                                cfg.ws_bridge_token = t.trim().to_string();
                            }
                        }
                        _ => {}
                    }
                    save_config(&st.data_dir, &cfg);
                    st.discord.update_config(cfg, reconnect_now);
                    if refresh_rows {
                        emitter.emit(&BridgeEvent::PluginSettingsRows {
                            plugin_id: PLUGIN_ID.to_string(),
                            rows: st.build_plugin_settings_rows(),
                        });
                    }
                }
            }

            "trigger_plugin_settings_button" => {
                match cmd.index {
                    Some(4) => {
                        let cfg = st.discord.config_snapshot();
                        st.discord.update_config(cfg, true);
                        st.discord.reconnect_now();
                        emitter.notify(
                            "Discord Settings Saved",
                            "Credentials saved and reconnecting to local Discord IPC.",
                        );
                        emitter.emit(&BridgeEvent::PluginSettingsRows {
                            plugin_id: PLUGIN_ID.to_string(),
                            rows: st.build_plugin_settings_rows(),
                        });
                    }
                    Some(5) => {
                        let cfg = st.discord.config_snapshot();
                        st.discord.update_config(cfg, false);
                        st.discord.trigger_authorize();
                        emitter.emit(&BridgeEvent::PluginSettingsRows {
                            plugin_id: PLUGIN_ID.to_string(),
                            rows: st.build_plugin_settings_rows(),
                        });
                    }
                    Some(7) => {
                        let cfg = st.discord.config_snapshot();
                        let port = cfg.cdp_port;
                        st.discord.update_config(cfg, true);
                        st.discord.reconnect_now();
                        emitter.notify(
                            "Connecting to DevTools Bridge",
                            &format!("Looking for Vesktop/Electron on 127.0.0.1:{port}…"),
                        );
                        emitter.emit(&BridgeEvent::PluginSettingsRows {
                            plugin_id: PLUGIN_ID.to_string(),
                            rows: st.build_plugin_settings_rows(),
                        });
                    }
                    Some(11) => {
                        let cfg = st.discord.config_snapshot();
                        let port = cfg.ws_bridge_port;
                        st.discord.update_config(cfg, true);
                        st.discord.reconnect_now();
                        emitter.notify(
                            "BallistaRPC Bridge Restarted",
                            &format!("Listening on ws://127.0.0.1:{port} for companion plugin."),
                        );
                        emitter.emit(&BridgeEvent::PluginSettingsRows {
                            plugin_id: PLUGIN_ID.to_string(),
                            rows: st.build_plugin_settings_rows(),
                        });
                    }
                    _ => {}
                }
            }

            "key_event" => {
                if let Some(slot) = cmd.slot.as_deref() {
                    match cmd.event.as_deref() {
                        Some("down") => {
                            st.handle_key_event(slot, true, &emitter);
                        }
                        Some("up") => {
                            st.handle_key_event(slot, false, &emitter);
                        }
                        Some("hold_start") => {
                            let is_notif_holding = st.slots.get(slot).is_some_and(|inst| {
                                action_stem(&inst.action_id) == "NotificationAction"
                                    && !inst.hold_triggered
                            });
                            if is_notif_holding {
                                st.execute_hold_action(slot, &emitter);
                            }
                        }
                        // Ignore synthetic "short_up" / "hold_stop" events so release logic
                        // (NotificationAction tap & PushToTalkAction mute) never double-fires!
                        _ => {}
                    }
                }
            }

            "dial_event" => {
                if let Some(slot) = cmd.slot.as_deref() {
                    let ev = cmd.event.as_deref().unwrap_or("");
                    let delta = cmd.delta.unwrap_or(0);
                    st.handle_dial_event(slot, ev, delta, cmd.norm_x, cmd.norm_y, &emitter);
                }
            }

            "theme_changed" => {
                // Native Discord icons use Discord brand palette; refresh if needed
                let _ = cmd.color.as_deref().and_then(draw::parse_hex_rgba);
            }

            "refresh_slot" => {
                if let Some(slot) = cmd.slot.as_deref() {
                    if let Some(m) = st.slots.get_mut(slot) {
                        m.resting_sent = false;
                        m.last_static_sig.clear();
                        m.last_emitted_state = None;
                        m.last_top_label = None;
                        m.last_bottom_label = None;
                    }
                    st.render_and_emit_slot(slot, &emitter, true);
                }
            }

            "shutdown" => {
                break;
            }
            _ => {}
        }
        st.wake_animator();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discord_ipc::{unicode_emoji_to_twemoji_url, ChannelInfo};
    use crate::protocol::pixmap_to_png;

    #[test]
    fn all_12_actions_use_symbolic_sidebar_icons_and_state_metadata() {
        let metas = PluginState::build_action_metas();
        assert_eq!(metas.len(), 12);

        let mut two_state_count = 0usize;
        for m in &metas {
            assert!(
                m.action_id.starts_with("com_oparada_BallistaDiscord::"),
                "Unexpected action_id: {}",
                m.action_id
            );
            assert!(
                m.icon_path.is_empty() || m.icon_path.ends_with("-symbolic.svg"),
                "Sidebar icon_path must be empty or -symbolic.svg (got '{}')",
                m.icon_path
            );
            assert!(
                m.icon_name.ends_with("-symbolic"),
                "Action {} must use a Freedesktop -symbolic icon_name (got '{}')",
                m.action_id,
                m.icon_name
            );
            if m.states.len() == 2 {
                two_state_count += 1;
            }
        }
        assert_eq!(two_state_count, 7, "Expected 7 two-state Discord actions");

        let selector_svg = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/discord-symbolic.svg");
        assert!(selector_svg.is_file(), "Missing assets/discord-symbolic.svg");
    }

    #[test]
    fn oneshot_gif_clips_decode_play_once_and_settle_to_strict_zero_fps_idle() {
        let bank = AssetBank::new(Some(Path::new(env!("CARGO_MANIFEST_DIR"))));

        // 1. Every one of the 10 bundled animated GIFs must sparse-decode cleanly into 144×144 frames
        //    (caching ONLY active + resting indices, never all 96 padding frames)
        for clip in AnimClip::ALL {
            let frames = bank
                .load_gif_frames(clip)
                .unwrap_or_else(|| panic!("Failed to decode bundled GIF: {}", clip.filename()));
            assert!(
                !frames.is_empty() && frames.len() <= 50,
                "Expected sparse frame cache (1..=50) for {} (got {})",
                clip.filename(),
                frames.len()
            );
            let f0 = frames.get(&0).expect("Resting frame 0 must be cached");
            assert_eq!((f0.width(), f0.height()), (144, 144));
        }

        // Verify exact resting frames used by 2-state keys are cached
        for (clip, idx) in [
            (AnimClip::Mute, 40usize),
            (AnimClip::Deafen, 40),
            (AnimClip::PushToTalk, 33),
            (AnimClip::InputMode, 42),
        ] {
            let frames = bank.load_gif_frames(clip).unwrap();
            assert!(
                frames.contains_key(&idx),
                "Missing resting frame {idx} in {}",
                clip.filename()
            );
        }

        // 2. All 16 one-shot ClipPlayback presets must stay in-bounds, never loop, and settle to 0 FPS idle
        let presets: Vec<(&str, ClipPlayback)> = vec![
            ("mute_on", ClipPlayback::mute_on()),
            ("mute_off", ClipPlayback::mute_off()),
            ("deafen_on", ClipPlayback::deafen_on()),
            ("deafen_off", ClipPlayback::deafen_off()),
            ("ptt_down", ClipPlayback::ptt_down()),
            ("ptt_up", ClipPlayback::ptt_up()),
            ("input_to_ptt", ClipPlayback::input_to_ptt()),
            ("input_to_va", ClipPlayback::input_to_va()),
            ("voice_join", ClipPlayback::voice_join()),
            ("voice_leave", ClipPlayback::voice_leave()),
            ("soundboard_blast", ClipPlayback::soundboard_blast()),
            ("text_channel_ping", ClipPlayback::text_channel_ping()),
            ("notification_ring", ClipPlayback::notification_ring()),
            ("notification_clear", ClipPlayback::notification_clear()),
            ("server_status_pulse", ClipPlayback::server_status_pulse()),
            ("call_mixer_pulse", ClipPlayback::call_mixer_pulse()),
        ];

        for (name, preset) in presets {
            let frames = bank.load_gif_frames(preset.clip).unwrap();
            assert!(
                !preset.frames.is_empty(),
                "Preset {name} must contain at least one motion frame"
            );
            for &idx in &preset.frames {
                assert!(
                    frames.contains_key(&idx),
                    "Preset {name} frame index {idx} missing from sparse cache for {}",
                    preset.clip.filename()
                );
            }

            let mut slot = SlotInstance::new(
                "com_oparada_BallistaDiscord::MuteAction".into(),
                HashMap::new(),
            );
            assert!(!slot.is_animating(None), "Idle slot must not loop or animate");

            slot.trigger_clip(preset.clone());
            assert!(slot.is_animating(None), "Triggered {name} clip must animate");

            // Advance 2 frames and verify duplicate trigger_clip does NOT stutter/reset cursor
            if let Some(ref mut cp) = slot.clip {
                cp.step(0.067);
            }
            let saved_cursor = slot.clip.as_ref().map(|c| c.cursor).unwrap_or(0);
            slot.trigger_clip(preset);
            assert_eq!(
                slot.clip.as_ref().map(|c| c.cursor).unwrap_or(0),
                saved_cursor,
                "Duplicate trigger_clip for {name} must not restart playback mid-clip"
            );

            // Step at 30 FPS until finished -> must settle strictly to 0 FPS idle
            let mut ticks = 0;
            while let Some(mut cp) = slot.clip.take() {
                if cp.step(1.0 / 30.0) {
                    slot.clip = Some(cp);
                }
                ticks += 1;
                assert!(
                    ticks < 60,
                    "Preset {name} must finish cleanly without looping (ticks={ticks})"
                );
            }
            assert!(
                !slot.is_animating(None),
                "Preset {name} must settle to strictly 0 FPS idle once finished"
            );
        }

        // 3. Fallback OneShotEffect (dials / custom icons) also settles strictly to 0 FPS idle
        let mut dial = SlotInstance::new(
            "com_oparada_BallistaDiscord::MuteAction".into(),
            HashMap::new(),
        );
        dial.trigger_effect(AnimKind::Flash, DISCORD_RED);
        assert!(dial.is_animating(None));
        let mut steps = 0;
        while let Some(mut eff) = dial.effect {
            if eff.step(0.033) {
                dial.effect = Some(eff);
            } else {
                dial.effect = None;
            }
            steps += 1;
            assert!(steps < 30);
        }
        assert!(!dial.is_animating(None));
    }

    #[test]
    fn all_animated_and_static_keys_and_transparent_dial_cards_render_cleanly() {
        let bank = AssetBank::new(Some(Path::new(env!("CARGO_MANIFEST_DIR"))));

        // Verify native resting GIF frames, active mid-clip GIF frames, and static PNG keys encode cleanly
        let mute_clip = ClipPlayback::mute_on();
        let sb_clip = ClipPlayback::soundboard_blast();
        let notif_clip = ClipPlayback::notification_ring();
        let key_frames = vec![
            render_animated_or_static_key(&bank, "unmute.png", Some((AnimClip::Mute, 0)), None, None, None, 0.0),
            render_animated_or_static_key(&bank, "mute.png", Some((AnimClip::Mute, 40)), None, Some(&mute_clip), None, 0.0),
            render_animated_or_static_key(&bank, "undeafen.png", Some((AnimClip::Deafen, 0)), None, None, None, 0.0),
            render_animated_or_static_key(&bank, "deafen.png", Some((AnimClip::Deafen, 40)), None, None, None, 0.0),
            render_animated_or_static_key(&bank, "push_to_talk.png", Some((AnimClip::PushToTalk, 0)), None, None, None, 0.0),
            render_animated_or_static_key(&bank, "push_to_talk_talking.png", Some((AnimClip::PushToTalk, 33)), None, None, None, 0.0),
            render_animated_or_static_key(&bank, "input_voice_activity.png", Some((AnimClip::InputMode, 0)), None, None, None, 0.0),
            render_animated_or_static_key(&bank, "input_push_to_talk.png", Some((AnimClip::InputMode, 42)), None, None, None, 0.0),
            render_animated_or_static_key(&bank, "camera_off.png", None, None, None, None, 0.0),
            render_animated_or_static_key(&bank, "camera_on.png", None, None, None, None, 0.0),
            render_animated_or_static_key(&bank, "screenshare.png", None, None, None, None, 0.0),
            render_animated_or_static_key(&bank, "screenshare_active.png", None, None, None, None, 0.0),
            render_soundboard_key(&bank, true, None, Some(&sb_clip), Some(OneShotEffect::new(AnimKind::SoundRipple, DISCORD_BLURPLE))),
            render_animated_or_static_key(&bank, "voice_channel_active.png", None, None, None, None, 0.0),
            render_animated_or_static_key(&bank, "text_channel.png", Some((AnimClip::TextChannel, 0)), None, None, None, 0.0),
            render_server_status_key(&bank, true, true, None, 14, 1280, None, None),
            render_notification_key(&bank, true, 7, None, false, Some(&notif_clip), None, 0.45),
        ];

        for (i, pm) in key_frames.iter().enumerate() {
            assert_eq!((pm.width(), pm.height()), (144, 144));
            let png = pixmap_to_png(pm).expect("encode key png");
            assert!(png.len() > 500, "Key {i} PNG unexpectedly small: {}B", png.len());
        }

        // Verify all 4 Stream Deck + Dial renderers keep transparent outer corners (alpha=0)
        let part = CallParticipant {
            user_id: "42".into(),
            username: "oscar".into(),
            display_name: "Oscar".into(),
            avatar_hash: None,
            volume: 120,
            mute: false,
            is_bot: false,
            suppressed: false,
        };
        let chs = vec![
            ChannelInfo { id: "1".into(), name: "Lobby".into(), kind: 2 },
            ChannelInfo { id: "2".into(), name: "Gaming".into(), kind: 2 },
        ];
        let dial_frames = vec![
            render_call_mixer_dial(&bank, true, true, "Squad", None, Some(&part), None, true, 120.0, 0, 3, None, 0.0),
            render_mute_dial(true, false, 85.0, None),
            render_deafen_dial(true, true, 130.0, None),
            render_voice_channel_dial(true, "Squad", &chs, 1, Some("2"), None),
        ];

        for (i, dpm) in dial_frames.iter().enumerate() {
            assert_eq!((dpm.width(), dpm.height()), (200, 100));
            assert_eq!(dpm.data()[3], 0, "Dial {i} top-left corner must be transparent for Touch Strip wallpapers");
            let png = pixmap_to_png(dpm).expect("encode dial png");
            let decoded = image::load_from_memory(&png).expect("decode dial png").to_rgba8();
            assert_eq!(decoded.get_pixel(0, 0).0[3], 0, "Dial {i} PNG must preserve corner transparency");
        }
    }

    #[test]
    fn two_state_previews_render_disconnected_assets_when_offline_and_active_when_online() {
        let bank = AssetBank::new(Some(Path::new(env!("CARGO_MANIFEST_DIR"))));
        let offline = DiscordState::default();
        assert!(!offline.is_online());

        let mut online = DiscordState::default();
        online.connected = true;
        online.authenticated = true;
        assert!(online.is_online());

        let cases = [
            ("com_oparada_BallistaDiscord::MuteAction", "mute_disconnected.png"),
            ("com_oparada_BallistaDiscord::DeafenAction", "deafen_disconnected.png"),
            ("com_oparada_BallistaDiscord::PushToTalkAction", "push_to_talk_disconnected.png"),
            ("com_oparada_BallistaDiscord::InputModeAction", "input_voice_activity_disconnected.png"),
            ("com_oparada_BallistaDiscord::VideoAction", "camera_disconnected.png"),
            ("com_oparada_BallistaDiscord::ScreenShareAction", "screenshare_disconnected.png"),
            ("com_oparada_BallistaDiscord::VoiceChannelAction", "voice_channel_disconnected.png"),
        ];

        for (action_id, expected_disconnected) in cases {
            let expected_pm = bank
                .load_named_scaled(expected_disconnected, 144, 144)
                .unwrap_or_else(|| panic!("missing disconnected asset {expected_disconnected}"));

            for st_idx in 0..=1 {
                let off_pm = render_two_state_preview_pixmap(&bank, action_id, &offline, st_idx, None);
                assert_eq!(
                    off_pm.data(),
                    expected_pm.data(),
                    "{action_id} state {st_idx} offline preview must match {expected_disconnected}"
                );

                let on_pm = render_two_state_preview_pixmap(&bank, action_id, &online, st_idx, None);
                assert_ne!(
                    on_pm.data(),
                    expected_pm.data(),
                    "{action_id} state {st_idx} online preview must switch back to connected icon"
                );
            }
        }

        // InputModeAction offline preview also respects PUSH_TO_TALK mode
        let mut offline_ptt = DiscordState::default();
        offline_ptt.input_mode = "PUSH_TO_TALK".into();
        let expected_ptt_disc = bank
            .load_named_scaled("input_push_to_talk_disconnected.png", 144, 144)
            .expect("missing input_push_to_talk_disconnected.png");
        let got_ptt_disc = render_two_state_preview_pixmap(
            &bank,
            "com_oparada_BallistaDiscord::InputModeAction",
            &offline_ptt,
            0,
            None,
        );
        assert_eq!(got_ptt_disc.data(), expected_ptt_disc.data());
    }

    #[test]
    fn twemoji_url_strips_variation_selector() {
        let url = unicode_emoji_to_twemoji_url("🔥").expect("fire emoji");
        assert!(url.ends_with("/1f525.png"), "got {url}");
        let url2 = unicode_emoji_to_twemoji_url("❤️").expect("heart emoji");
        assert!(url2.ends_with("/2764.png"), "got {url2}");
    }

    #[tokio::test]
    async fn plugin_settings_rows_adapt_cleanly_across_all_three_client_modes() {
        let tmp = std::env::temp_dir().join(format!("ballista_discord_cfg_{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&tmp);
        let (ntx, _nrx) = mpsc::unbounded_channel();
        let discord = DiscordClient::start(
            discord_ipc::DiscordConfig::default(),
            tmp.clone(),
            tmp.clone(),
            ntx,
        );
        let plugin = PluginState {
            plugin_dir: None,
            data_dir: tmp.clone(),
            cache_dir: tmp.clone(),
            assets: AssetBank::new(None),
            discord: discord.clone(),
            slots: HashMap::new(),
            anim_notify: Arc::new(Notify::new()),
        };

        // Mode 0: Official Discord IPC -> OAuth rows visible, CDP & WS rows hidden
        let r_off = plugin.build_plugin_settings_rows();
        assert_eq!(r_off[0].selected, 0);
        assert!(r_off[1].visible && r_off[2].visible && r_off[5].visible);
        assert!(!r_off[6].visible && !r_off[9].visible);
        assert!(r_off[13].visible);

        // Mode 1: Vesktop / Third-Party CDP -> DevTools port visible, OAuth & WS hidden
        let mut cfg = discord.config_snapshot();
        cfg.client_mode = ClientMode::ThirdPartyCdp;
        discord.update_config(cfg.clone(), false);
        let r_cdp = plugin.build_plugin_settings_rows();
        assert_eq!(r_cdp[0].selected, 1);
        assert!(!r_cdp[1].visible && !r_cdp[5].visible);
        assert!(r_cdp[6].visible && r_cdp[7].visible && r_cdp[8].visible);
        assert!(!r_cdp[9].visible);
        assert!(r_cdp[13].visible);

        // Mode 2: Vencord / Equicord BallistaRPC Plugin -> WS port & token visible, OAuth & CDP hidden
        cfg.client_mode = ClientMode::ThirdPartyPlugin;
        discord.update_config(cfg, false);
        let r_ws = plugin.build_plugin_settings_rows();
        assert_eq!(r_ws[0].selected, 2);
        assert!(!r_ws[1].visible && !r_ws[6].visible);
        assert!(r_ws[9].visible && r_ws[10].visible && r_ws[11].visible && r_ws[12].visible);
        assert!(r_ws[13].visible);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn server_status_signature_invalidates_when_cached_guild_icon_lands_and_cdn_urls_normalize() {
        assert_eq!(
            discord_ipc::normalize_discord_cdn_image_url(
                "https://cdn.discordapp.com/icons/110175050006577152/a_deadbeef.webp?size=128"
            ),
            "https://cdn.discordapp.com/icons/110175050006577152/a_deadbeef.png?size=128"
        );
        assert_eq!(
            discord_ipc::normalize_discord_cdn_image_url(
                "https://cdn.discordapp.com/icons/42/abc.gif"
            ),
            "https://cdn.discordapp.com/icons/42/abc.png"
        );
        assert_eq!(
            discord_ipc::normalize_discord_cdn_image_url("https://example.com/foo.webp"),
            "https://example.com/foo.webp"
        );

        let tmp = std::env::temp_dir().join(format!("ballista_discord_icon_{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&tmp);
        let (ntx, _nrx) = mpsc::unbounded_channel();
        let discord = DiscordClient::start(
            discord_ipc::DiscordConfig::default(),
            tmp.clone(),
            tmp.clone(),
            ntx,
        );
        let plugin = PluginState {
            plugin_dir: None,
            data_dir: tmp.clone(),
            cache_dir: tmp.clone(),
            assets: AssetBank::new(None),
            discord: discord.clone(),
            slots: HashMap::new(),
            anim_notify: Arc::new(Notify::new()),
        };

        let mut settings: HashMap<String, Value> = HashMap::new();
        settings.insert("guild_id".into(), json!("110175050006577152"));
        settings.insert("use_server_icon".into(), json!(true));
        let inst = SlotInstance::new(
            "com_oparada_BallistaDiscord::ServerStatusAction".into(),
            settings,
        );
        let mut dstate = DiscordState::default();
        dstate.connected = true;
        dstate.authenticated = true;

        let sig_before = plugin.slot_state_signature("dev::k0", &inst, &dstate);
        assert!(!discord.has_cached_asset("guild_icons", "110175050006577152"));

        // Simulate prefetch_image finishing and writing guild_icons/110175050006577152.png
        let icon_dir = tmp.join("guild_icons");
        std::fs::create_dir_all(&icon_dir).unwrap();
        std::fs::write(icon_dir.join("110175050006577152.png"), b"png").unwrap();
        assert!(discord.has_cached_asset("guild_icons", "110175050006577152"));

        let sig_after = plugin.slot_state_signature("dev::k0", &inst, &dstate);
        assert_ne!(
            sig_before, sig_after,
            "ServerStatusAction signature must change when guild icon arrives so AssetReady re-renders the key"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
