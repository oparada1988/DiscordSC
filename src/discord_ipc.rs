use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::process::Command as TokioCommand;
use tokio::sync::{mpsc, Notify};
use uuid::Uuid;

const DISCORD_TOKEN_URL: &str = "https://discord.com/api/oauth2/token";
const HTTP_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/128.0.0.0 Safari/537.36";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ClientMode {
    /// Official Discord Desktop (Stable / PTB / Canary / Flatpak / Snap) via native local IPC
    #[default]
    OfficialIpc,
    /// Third-Party Electron Client (Vesktop / Equibop / Legcord / ArmCord) via Chrome DevTools Protocol
    ThirdPartyCdp,
    /// Third-Party Client via Vencord / Equicord BallistaRPC Companion Plugin (Local WebSocket server)
    ThirdPartyPlugin,
}

impl ClientMode {
    pub fn as_index(self) -> usize {
        match self {
            Self::OfficialIpc => 0,
            Self::ThirdPartyCdp => 1,
            Self::ThirdPartyPlugin => 2,
        }
    }

    pub fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::ThirdPartyCdp,
            2 => Self::ThirdPartyPlugin,
            _ => Self::OfficialIpc,
        }
    }
}

fn default_cdp_port() -> u16 {
    9222
}

fn default_ws_bridge_port() -> u16 {
    6469
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscordConfig {
    #[serde(default)]
    pub client_mode: ClientMode,
    #[serde(default = "default_cdp_port")]
    pub cdp_port: u16,
    #[serde(default = "default_ws_bridge_port")]
    pub ws_bridge_port: u16,
    #[serde(default)]
    pub ws_bridge_token: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_secret: String,
    #[serde(default = "default_redirect_uri")]
    pub redirect_uri: String,
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
}

fn default_redirect_uri() -> String {
    "http://localhost:9000".to_string()
}

impl Default for DiscordConfig {
    fn default() -> Self {
        Self {
            client_mode: ClientMode::OfficialIpc,
            cdp_port: default_cdp_port(),
            ws_bridge_port: default_ws_bridge_port(),
            ws_bridge_token: String::new(),
            client_id: String::new(),
            client_secret: String::new(),
            redirect_uri: default_redirect_uri(),
            access_token: String::new(),
            refresh_token: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiscordUser {
    pub id: String,
    pub username: String,
    pub global_name: String,
    pub avatar: Option<String>,
}

impl DiscordUser {
    pub fn display_name(&self) -> &str {
        if !self.global_name.is_empty() {
            &self.global_name
        } else if !self.username.is_empty() {
            &self.username
        } else {
            "Discord User"
        }
    }
}

#[derive(Debug, Clone)]
pub struct GuildInfo {
    pub id: String,
    pub name: String,
    pub icon_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ChannelInfo {
    pub id: String,
    pub name: String,
    pub kind: u64, // 0=text, 2=voice, 5=announcement, 13=stage
}

#[derive(Debug, Clone)]
pub struct SoundboardSound {
    pub sound_id: String,
    pub name: String,
    pub source_guild_id: Option<String>,
    pub emoji_id: Option<String>,
    pub emoji_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CallParticipant {
    pub user_id: String,
    pub username: String,
    pub display_name: String,
    pub avatar_hash: Option<String>,
    pub volume: u32,
    pub mute: bool,
    pub is_bot: bool,
    pub suppressed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UnreadNotification {
    pub author_id: String,
    pub channel_id: Option<String>,
    #[serde(default)]
    pub guild_id: Option<String>,
    pub username: String,
    pub avatar_hash: Option<String>,
    pub icon_url: Option<String>,
    pub count: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServerStatsPersist {
    #[serde(default)]
    pub unreads: HashMap<String, u32>,
    #[serde(default)]
    pub unread_channels: HashMap<String, u32>,
    #[serde(default)]
    pub online: HashMap<String, u32>,
}

#[derive(Debug, Clone)]
pub struct DiscordState {
    pub connected: bool,
    pub authenticated: bool,
    pub authorizing: bool,
    pub status_message: String,
    pub client_label: String,
    pub user: DiscordUser,
    pub mute: bool,
    pub deaf: bool,
    pub video_enabled: bool,
    pub screen_sharing: bool,
    pub input_mode: String, // "VOICE_ACTIVITY" or "PUSH_TO_TALK"
    pub input_volume: f64,  // 0.0..=100.0
    pub output_volume: f64, // 0.0..=200.0
    pub guilds: Vec<GuildInfo>,
    pub guild_channels: HashMap<String, Vec<ChannelInfo>>,
    pub guild_sounds: HashMap<String, Vec<SoundboardSound>>,
    pub soundboard_rpc_unsupported: bool,
    pub active_voice_channel_id: Option<String>,
    pub active_voice_guild_id: Option<String>,
    pub active_voice_channel_name: String,
    pub participants: Vec<CallParticipant>,
    pub speaking_users: HashSet<String>,
    pub unread_notifications: Vec<UnreadNotification>,
    pub server_unreads: HashMap<String, u32>,
    pub server_unread_channels: HashMap<String, u32>,
    pub server_online: HashMap<String, u32>,
}

impl Default for DiscordState {
    fn default() -> Self {
        Self {
            connected: false,
            authenticated: false,
            authorizing: false,
            status_message: "Waiting for Discord desktop client…".to_string(),
            client_label: "Discord IPC".to_string(),
            user: DiscordUser::default(),
            mute: false,
            deaf: false,
            video_enabled: false,
            screen_sharing: false,
            input_mode: "VOICE_ACTIVITY".to_string(),
            input_volume: 100.0,
            output_volume: 100.0,
            guilds: Vec::new(),
            guild_channels: HashMap::new(),
            guild_sounds: HashMap::new(),
            soundboard_rpc_unsupported: false,
            active_voice_channel_id: None,
            active_voice_guild_id: None,
            active_voice_channel_name: String::new(),
            participants: Vec::new(),
            speaking_users: HashSet::new(),
            unread_notifications: Vec::new(),
            server_unreads: HashMap::new(),
            server_unread_channels: HashMap::new(),
            server_online: HashMap::new(),
        }
    }
}

impl DiscordState {
    pub fn is_online(&self) -> bool {
        self.connected && self.authenticated
    }

    pub fn guild_name(&self, guild_id: &str) -> Option<&str> {
        self.guilds
            .iter()
            .find(|g| g.id == guild_id)
            .map(|g| g.name.as_str())
    }

    pub fn guild_icon_url(&self, guild_id: &str) -> Option<&str> {
        self.guilds
            .iter()
            .find(|g| g.id == guild_id)
            .and_then(|g| g.icon_url.as_deref())
    }

    pub fn voice_channels_for_guild(&self, guild_id: &str) -> Vec<ChannelInfo> {
        self.guild_channels
            .get(guild_id)
            .map(|chs| {
                chs.iter()
                    .filter(|c| c.kind == 2 || c.kind == 13)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn text_channels_for_guild(&self, guild_id: &str) -> Vec<ChannelInfo> {
        self.guild_channels
            .get(guild_id)
            .map(|chs| {
                chs.iter()
                    .filter(|c| c.kind == 0 || c.kind == 5)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn find_sound(&self, guild_id: &str, sound_id: &str) -> Option<SoundboardSound> {
        if let Some(list) = self.guild_sounds.get(guild_id) {
            if let Some(s) = list.iter().find(|s| s.sound_id == sound_id) {
                return Some(s.clone());
            }
        }
        for list in self.guild_sounds.values() {
            if let Some(s) = list.iter().find(|s| s.sound_id == sound_id) {
                return Some(s.clone());
            }
        }
        None
    }

    pub fn total_unread_notifications(&self) -> u32 {
        self.unread_notifications.iter().map(|n| n.count).sum()
    }
}

#[derive(Debug, Clone)]
pub enum DiscordNotification {
    ConnectionChanged(bool),
    VoiceSettingsChanged {
        mute_changed: bool,
        deaf_changed: bool,
        mode_changed: bool,
    },
    MediaStreamChanged {
        video_changed: bool,
        screen_share_changed: bool,
    },
    VoiceChannelChanged,
    ParticipantsChanged,
    SpeakingChanged,
    ListsChanged,
    NotificationReceived,
    NotificationsUpdated,
    ServerStatsChanged,
    AssetReady,
    AuthStatusChanged {
        toast: Option<(String, String)>,
    },
    SoundboardFeedback {
        slot: String,
        ok: bool,
        label: Option<String>,
    },
    ActionFeedback {
        slot: String,
        label: String,
    },
}

pub(crate) enum IpcAction {
    Reconnect,
    AuthorizeNow,
    SendRaw {
        cmd: String,
        args: Option<Value>,
        evt: Option<String>,
        kind: PendingKind,
    },
    PlaySoundboard {
        slot: String,
        sound_id: String,
        guild_id: String,
    },
    SetVideoEnabled {
        slot: String,
        enabled: bool,
    },
    ToggleScreenShare {
        slot: String,
    },
    RefreshGuildStats {
        guild_id: String,
    },
    SelectGuild {
        guild_id: String,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum PendingKind {
    Ignore,
    Authenticate { allow_fallback: bool },
    Authorize { manual: bool },
    GetVoiceSettings,
    GetSelectedVoiceChannel,
    GetGuilds,
    GetChannels { guild_id: String, update_stats: bool },
    GetSoundboardSounds { guild_id: String },
    SubscribeNotification,
    PlaySoundboardVoiceCheck {
        slot: String,
        sound_id: String,
        guild_id: String,
    },
    PlaySoundboardHydrate {
        slot: String,
        sound_id: String,
        channel_id: String,
    },
    PlaySoundboardResult {
        slot: String,
    },
    ToggleMediaResult {
        slot: String,
        kind: &'static str,
    },
}

#[derive(Clone)]
pub struct DiscordClient {
    pub state: Arc<RwLock<DiscordState>>,
    config: Arc<RwLock<DiscordConfig>>,
    data_dir: PathBuf,
    cache_dir: PathBuf,
    http: reqwest::Client,
    action_tx: mpsc::UnboundedSender<IpcAction>,
    wake_notify: Arc<Notify>,
    notif_tx: mpsc::UnboundedSender<DiscordNotification>,
    fetching_assets: Arc<Mutex<HashSet<String>>>,
    last_me_guilds_fetch: Arc<Mutex<Option<Instant>>>,
}

impl DiscordClient {
    pub fn start(
        config: DiscordConfig,
        data_dir: PathBuf,
        cache_dir: PathBuf,
        notif_tx: mpsc::UnboundedSender<DiscordNotification>,
    ) -> Self {
        let mut initial_state = DiscordState::default();
        initial_state.unread_notifications = load_unread_notifications(&data_dir);
        let stats = load_server_stats(&data_dir);
        initial_state.server_unreads = stats.unreads;
        initial_state.server_unread_channels = stats.unread_channels;
        initial_state.server_online = stats.online;
        match config.client_mode {
            ClientMode::OfficialIpc => {
                if config.client_id.trim().is_empty() {
                    initial_state.status_message =
                        "Enter your Discord Developer Client ID & Secret below, then click Authorize."
                            .into();
                }
            }
            ClientMode::ThirdPartyCdp => {
                initial_state.client_label = "Vesktop / Third-Party (CDP)".into();
                initial_state.status_message = format!(
                    "Waiting for Vesktop/Electron DevTools on 127.0.0.1:{}…",
                    config.cdp_port
                );
            }
            ClientMode::ThirdPartyPlugin => {
                initial_state.client_label = "BallistaRPC Plugin".into();
                initial_state.status_message = format!(
                    "Listening on ws://127.0.0.1:{} · Waiting for BallistaRPC plugin…",
                    config.ws_bridge_port
                );
            }
        }

        let state = Arc::new(RwLock::new(initial_state));
        let cfg_arc = Arc::new(RwLock::new(config));
        let wake_notify = Arc::new(Notify::new());
        let (action_tx, action_rx) = mpsc::unbounded_channel();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent(HTTP_USER_AGENT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let client = Self {
            state: state.clone(),
            config: cfg_arc.clone(),
            data_dir: data_dir.clone(),
            cache_dir: cache_dir.clone(),
            http: http.clone(),
            action_tx,
            wake_notify: wake_notify.clone(),
            notif_tx: notif_tx.clone(),
            fetching_assets: Arc::new(Mutex::new(HashSet::new())),
            last_me_guilds_fetch: Arc::new(Mutex::new(None)),
        };

        let runner = client.clone();
        tokio::spawn(async move {
            runner.run_loop(action_rx).await;
        });

        client
    }

    pub fn config_snapshot(&self) -> DiscordConfig {
        self.config.read().unwrap().clone()
    }

    pub(crate) fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub(crate) fn http_client(&self) -> &reqwest::Client {
        &self.http
    }

    pub(crate) fn emit_notif(&self, notif: DiscordNotification) {
        let _ = self.notif_tx.send(notif);
    }

    pub(crate) async fn wake_notified(&self) {
        self.wake_notify.notified().await;
    }

    pub fn update_config(&self, new_cfg: DiscordConfig, reconnect: bool) {
        {
            let mut guard = self.config.write().unwrap();
            *guard = new_cfg.clone();
        }
        save_config(&self.data_dir, &new_cfg);
        if reconnect {
            let _ = self.action_tx.send(IpcAction::Reconnect);
            self.wake_notify.notify_one();
        }
    }

    pub fn reconnect_now(&self) {
        let _ = self.action_tx.send(IpcAction::Reconnect);
        self.wake_notify.notify_one();
    }

    pub fn trigger_authorize(&self) {
        let _ = self.action_tx.send(IpcAction::AuthorizeNow);
        self.wake_notify.notify_one();
    }

    pub fn set_voice_mute(&self, mute: bool) {
        let _ = self.action_tx.send(IpcAction::SendRaw {
            cmd: "SET_VOICE_SETTINGS".into(),
            args: Some(json!({ "mute": mute })),
            evt: None,
            kind: PendingKind::Ignore,
        });
    }

    pub fn set_voice_deaf(&self, deaf: bool) {
        let _ = self.action_tx.send(IpcAction::SendRaw {
            cmd: "SET_VOICE_SETTINGS".into(),
            args: Some(json!({ "deaf": deaf })),
            evt: None,
            kind: PendingKind::Ignore,
        });
    }

    pub fn set_voice_input_mode(&self, mode_type: &str) {
        let _ = self.action_tx.send(IpcAction::SendRaw {
            cmd: "SET_VOICE_SETTINGS".into(),
            args: Some(json!({ "mode": { "type": mode_type } })),
            evt: None,
            kind: PendingKind::Ignore,
        });
    }

    pub fn set_input_volume(&self, volume: f64) {
        let clamped = volume.clamp(0.0, 100.0);
        {
            let mut st = self.state.write().unwrap();
            st.input_volume = clamped;
        }
        let _ = self.action_tx.send(IpcAction::SendRaw {
            cmd: "SET_VOICE_SETTINGS".into(),
            args: Some(json!({ "input": { "volume": clamped } })),
            evt: None,
            kind: PendingKind::Ignore,
        });
    }

    pub fn set_output_volume(&self, volume: f64) {
        let clamped = volume.clamp(0.0, 200.0);
        {
            let mut st = self.state.write().unwrap();
            st.output_volume = clamped;
        }
        let _ = self.action_tx.send(IpcAction::SendRaw {
            cmd: "SET_VOICE_SETTINGS".into(),
            args: Some(json!({ "output": { "volume": clamped } })),
            evt: None,
            kind: PendingKind::Ignore,
        });
    }

    pub fn select_voice_channel(&self, channel_id: Option<String>) {
        let args = match channel_id {
            Some(cid) => json!({ "channel_id": cid, "force": true }),
            None => json!({ "channel_id": Value::Null, "force": true }),
        };
        let _ = self.action_tx.send(IpcAction::SendRaw {
            cmd: "SELECT_VOICE_CHANNEL".into(),
            args: Some(args),
            evt: None,
            kind: PendingKind::Ignore,
        });
    }

    pub fn select_text_channel(&self, channel_id: String) {
        let _ = self.action_tx.send(IpcAction::SendRaw {
            cmd: "SELECT_TEXT_CHANNEL".into(),
            args: Some(json!({ "channel_id": channel_id })),
            evt: None,
            kind: PendingKind::Ignore,
        });
    }

    pub fn select_guild(&self, guild_id: String) {
        if guild_id.is_empty() {
            return;
        }
        let _ = self.action_tx.send(IpcAction::SelectGuild { guild_id });
    }

    pub fn set_user_voice_settings(&self, user_id: &str, volume: Option<u32>, mute: Option<bool>) {
        let mut args = serde_json::Map::new();
        args.insert("user_id".into(), json!(user_id));
        if let Some(v) = volume {
            args.insert("volume".into(), json!(v.min(200)));
        }
        if let Some(m) = mute {
            args.insert("mute".into(), json!(m));
        }
        {
            let mut st = self.state.write().unwrap();
            if let Some(p) = st.participants.iter_mut().find(|p| p.user_id == user_id) {
                if let Some(v) = volume {
                    p.volume = v.min(200);
                }
                if let Some(m) = mute {
                    p.mute = m;
                }
            }
        }
        let _ = self.action_tx.send(IpcAction::SendRaw {
            cmd: "SET_USER_VOICE_SETTINGS".into(),
            args: Some(Value::Object(args)),
            evt: None,
            kind: PendingKind::Ignore,
        });
    }

    pub fn refresh_selected_voice_channel(&self) {
        let _ = self.action_tx.send(IpcAction::SendRaw {
            cmd: "GET_SELECTED_VOICE_CHANNEL".into(),
            args: None,
            evt: None,
            kind: PendingKind::GetSelectedVoiceChannel,
        });
    }

    pub fn refresh_guilds(&self) {
        let _ = self.action_tx.send(IpcAction::SendRaw {
            cmd: "GET_GUILDS".into(),
            args: None,
            evt: None,
            kind: PendingKind::GetGuilds,
        });
    }

    pub fn fetch_guild_channels(&self, guild_id: &str) {
        if guild_id.is_empty() {
            return;
        }
        let _ = self.action_tx.send(IpcAction::SendRaw {
            cmd: "GET_CHANNELS".into(),
            args: Some(json!({ "guild_id": guild_id })),
            evt: None,
            kind: PendingKind::GetChannels {
                guild_id: guild_id.to_string(),
                update_stats: false,
            },
        });
    }

    pub fn fetch_guild_sounds(&self, guild_id: &str) {
        if guild_id.is_empty() {
            return;
        }
        let _ = self.action_tx.send(IpcAction::SendRaw {
            cmd: "GET_SOUNDBOARD_SOUNDS".into(),
            args: Some(json!({ "guild_id": guild_id })),
            evt: None,
            kind: PendingKind::GetSoundboardSounds {
                guild_id: guild_id.to_string(),
            },
        });
    }

    pub fn fetch_guild_stats(&self, guild_id: &str) {
        if guild_id.is_empty() {
            return;
        }
        let _ = self.action_tx.send(IpcAction::RefreshGuildStats {
            guild_id: guild_id.to_string(),
        });
    }

    pub fn play_soundboard_sound(&self, slot: &str, sound_id: &str, guild_id: &str) {
        let _ = self.action_tx.send(IpcAction::PlaySoundboard {
            slot: slot.to_string(),
            sound_id: sound_id.to_string(),
            guild_id: guild_id.to_string(),
        });
    }

    pub fn set_video_enabled(&self, slot: &str, enabled: bool) {
        let _ = self.action_tx.send(IpcAction::SetVideoEnabled {
            slot: slot.to_string(),
            enabled,
        });
    }

    pub fn toggle_screen_share(&self, slot: &str) {
        let _ = self.action_tx.send(IpcAction::ToggleScreenShare {
            slot: slot.to_string(),
        });
    }

    pub fn clear_server_unreads(&self, guild_id: &str) {
        if guild_id.is_empty() {
            return;
        }
        let persist = {
            let mut st = self.state.write().unwrap();
            st.server_unreads.insert(guild_id.to_string(), 0);
            st.server_unread_channels.insert(guild_id.to_string(), 0);
            ServerStatsPersist {
                unreads: st.server_unreads.clone(),
                unread_channels: st.server_unread_channels.clone(),
                online: st.server_online.clone(),
            }
        };
        save_server_stats(&self.data_dir, &persist);
    }

    pub fn pop_notification_at(&self, index: usize) -> Option<UnreadNotification> {
        let (popped, snapshot) = {
            let mut st = self.state.write().unwrap();
            if st.unread_notifications.is_empty() {
                return None;
            }
            let idx = index % st.unread_notifications.len();
            let item = st.unread_notifications.remove(idx);
            (Some(item), st.unread_notifications.clone())
        };
        save_unread_notifications(&self.data_dir, &snapshot);
        popped
    }

    pub fn clear_all_notifications(&self) {
        let snapshot = {
            let mut st = self.state.write().unwrap();
            st.unread_notifications.clear();
            st.unread_notifications.clone()
        };
        save_unread_notifications(&self.data_dir, &snapshot);
        let _ = self.notif_tx.send(DiscordNotification::NotificationsUpdated);
    }

    pub fn clear_notifications_for_channel(&self, channel_id: &str) {
        if channel_id.is_empty() {
            return;
        }
        let (changed, snapshot) = {
            let mut st = self.state.write().unwrap();
            let before = st.unread_notifications.len();
            st.unread_notifications
                .retain(|n| n.channel_id.as_deref() != Some(channel_id));
            let changed = st.unread_notifications.len() != before;
            (changed, st.unread_notifications.clone())
        };
        if changed {
            save_unread_notifications(&self.data_dir, &snapshot);
            let _ = self.notif_tx.send(DiscordNotification::NotificationsUpdated);
        }
    }

    pub fn clear_notifications_for_guild(&self, guild_id: &str) {
        if guild_id.is_empty() {
            return;
        }
        let (changed, snapshot) = {
            let mut st = self.state.write().unwrap();
            let before = st.unread_notifications.len();
            st.unread_notifications
                .retain(|n| n.guild_id.as_deref() != Some(guild_id));
            let changed = st.unread_notifications.len() != before;
            (changed, st.unread_notifications.clone())
        };
        if changed {
            save_unread_notifications(&self.data_dir, &snapshot);
            let _ = self.notif_tx.send(DiscordNotification::NotificationsUpdated);
        }
    }

    pub fn sync_unread_notification_channels(&self, active_unread_channels: &HashSet<String>) {
        let (changed, snapshot) = {
            let mut st = self.state.write().unwrap();
            let before = st.unread_notifications.len();
            st.unread_notifications.retain(|n| {
                n.channel_id
                    .as_deref()
                    .is_some_and(|cid| active_unread_channels.contains(cid))
            });
            let changed = st.unread_notifications.len() != before;
            (changed, st.unread_notifications.clone())
        };
        if changed {
            save_unread_notifications(&self.data_dir, &snapshot);
            let _ = self.notif_tx.send(DiscordNotification::NotificationsUpdated);
        }
    }

    pub fn has_cached_asset(&self, category: &str, key: &str) -> bool {
        if key.is_empty() {
            return false;
        }
        self.cache_dir
            .join(category)
            .join(format!("{key}.png"))
            .is_file()
    }

    pub fn cached_guild_icon_path(&self, guild_id: &str) -> Option<PathBuf> {
        if guild_id.is_empty() {
            return None;
        }
        let path = self.cache_dir.join("guild_icons").join(format!("{guild_id}.png"));
        if path.is_file() {
            return Some(path);
        }
        let url = self.state.read().unwrap().guild_icon_url(guild_id).map(|s| s.to_string());
        if let Some(u) = url {
            self.prefetch_image("guild_icons", guild_id, u);
        }
        None
    }

    pub fn cached_avatar_path(
        &self,
        user_id: &str,
        avatar_hash: Option<&str>,
        icon_url: Option<&str>,
    ) -> Option<PathBuf> {
        if user_id.is_empty() {
            return None;
        }
        let path = self.cache_dir.join("avatars").join(format!("{user_id}.png"));
        if path.is_file() {
            return Some(path);
        }
        let url = if let Some(u) = icon_url.filter(|s| !s.is_empty()) {
            u.to_string()
        } else if let Some(h) = avatar_hash.filter(|s| !s.is_empty()) {
            format!("https://cdn.discordapp.com/avatars/{user_id}/{h}.png?size=128")
        } else {
            let idx = user_id
                .trim_start_matches("guild_")
                .parse::<u64>()
                .map(|n| n % 5)
                .unwrap_or(0);
            format!("https://cdn.discordapp.com/embed/avatars/{idx}.png")
        };
        self.prefetch_image("avatars", user_id, url);
        None
    }

    pub fn cached_sound_icon_path(
        &self,
        sound_id: &str,
        emoji_id: Option<&str>,
        emoji_name: Option<&str>,
    ) -> Option<PathBuf> {
        if sound_id.is_empty() {
            return None;
        }
        let path = self
            .cache_dir
            .join("soundboard_icons")
            .join(format!("{sound_id}.png"));
        if path.is_file() {
            return Some(path);
        }
        let url = if let Some(eid) = emoji_id.filter(|s| !s.is_empty()) {
            Some(format!(
                "https://cdn.discordapp.com/emojis/{eid}.png?size=128&quality=lossless"
            ))
        } else if let Some(ename) = emoji_name.filter(|s| !s.is_empty()) {
            unicode_emoji_to_twemoji_url(ename)
        } else {
            None
        };
        if let Some(u) = url {
            self.prefetch_image("soundboard_icons", sound_id, u);
        }
        None
    }

    fn prefetch_image(&self, category: &str, key: &str, url: String) {
        let dedup_key = format!("{category}/{key}");
        {
            let mut set = self.fetching_assets.lock().unwrap();
            if !set.insert(dedup_key.clone()) {
                return;
            }
        }
        let dir = self.cache_dir.join(category);
        let dest = dir.join(format!("{key}.png"));
        let tmp = dir.join(format!("{key}.tmp.png"));
        let fetch_url = normalize_discord_cdn_image_url(&url);
        let http = self.http.clone();
        let notif_tx = self.notif_tx.clone();
        let fetching = self.fetching_assets.clone();
        tokio::spawn(async move {
            let _ = fs::create_dir_all(&dir);
            if let Ok(resp) = http.get(&fetch_url).send().await {
                if resp.status().is_success() {
                    if let Ok(bytes) = resp.bytes().await {
                        if !bytes.is_empty() && image::load_from_memory(&bytes).is_ok() {
                            if fs::write(&tmp, &bytes).is_ok() {
                                let _ = fs::rename(&tmp, &dest);
                                let _ = notif_tx.send(DiscordNotification::AssetReady);
                            }
                        }
                    }
                }
            }
            if let Ok(mut set) = fetching.lock() {
                set.remove(&dedup_key);
            }
        });
    }

    async fn run_loop(&self, mut action_rx: mpsc::UnboundedReceiver<IpcAction>) {
        let mut consecutive_failures: u32 = 0;
        let mut pending_manual_auth = false;

        loop {
            let cfg = self.config_snapshot();
            match cfg.client_mode {
                ClientMode::ThirdPartyCdp => {
                    crate::third_party_bridge::run_cdp_cycle(self, &mut action_rx, cfg.cdp_port)
                        .await;
                    tokio::select! {
                        _ = self.wake_notify.notified() => {}
                        maybe = action_rx.recv() => {
                            if maybe.is_none() {
                                return;
                            }
                        }
                        _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                    }
                    continue;
                }
                ClientMode::ThirdPartyPlugin => {
                    crate::third_party_bridge::run_ws_plugin_server(
                        self,
                        &mut action_rx,
                        cfg.ws_bridge_port,
                    )
                    .await;
                    tokio::select! {
                        _ = self.wake_notify.notified() => {}
                        maybe = action_rx.recv() => {
                            if maybe.is_none() {
                                return;
                            }
                        }
                        _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                    }
                    continue;
                }
                ClientMode::OfficialIpc => {}
            }

            if cfg.client_id.trim().is_empty() {
                {
                    let mut st = self.state.write().unwrap();
                    st.connected = false;
                    st.authenticated = false;
                    st.authorizing = false;
                    st.status_message =
                        "Enter your Discord Client ID & Secret in settings, then click Authorize."
                            .into();
                }
                let _ = self.notif_tx.send(DiscordNotification::ConnectionChanged(false));

                tokio::select! {
                    _ = self.wake_notify.notified() => {}
                    maybe = action_rx.recv() => {
                        match maybe {
                            Some(IpcAction::AuthorizeNow) => {
                                let cur = self.config_snapshot();
                                if cur.client_id.trim().is_empty() || cur.client_secret.trim().is_empty() {
                                    let _ = self.notif_tx.send(DiscordNotification::AuthStatusChanged {
                                        toast: Some((
                                            "Discord Credentials Required".into(),
                                            "Enter both Client ID and Client Secret first.".into(),
                                        )),
                                    });
                                } else {
                                    pending_manual_auth = true;
                                }
                            }
                            None => return,
                            _ => {}
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_secs(4)) => {}
                }
                continue;
            }

            // Connect to local Discord IPC socket (or Flatpak host bridge)
            match connect_ipc_transport().await {
                Ok(transport) => {
                    consecutive_failures = 0;
                    {
                        let mut st = self.state.write().unwrap();
                        st.connected = true;
                        st.authenticated = false;
                        st.status_message = "Connected to Discord IPC · Handshaking…".into();
                    }
                    let _ = self
                        .notif_tx
                        .send(DiscordNotification::AuthStatusChanged { toast: None });

                    let res = self
                        .run_connected_session(transport, &mut action_rx, &mut pending_manual_auth)
                        .await;
                    if let Err(err) = res {
                        eprintln!("[ballista-discord] IPC session ended: {err}");
                    }

                    // Mark disconnected
                    {
                        let mut st = self.state.write().unwrap();
                        st.connected = false;
                        st.authenticated = false;
                        st.authorizing = false;
                        st.active_voice_channel_id = None;
                        st.active_voice_guild_id = None;
                        st.video_enabled = false;
                        st.screen_sharing = false;
                        st.participants.clear();
                        st.speaking_users.clear();
                        st.status_message =
                            "Discord disconnected · Waiting for Discord desktop client…".into();
                    }
                    let _ = self
                        .notif_tx
                        .send(DiscordNotification::ConnectionChanged(false));
                }
                Err(_) => {
                    consecutive_failures = consecutive_failures.saturating_add(1);
                    {
                        let mut st = self.state.write().unwrap();
                        st.connected = false;
                        st.authenticated = false;
                        st.authorizing = false;
                        st.status_message =
                            "Discord desktop client not running · Retrying local IPC…".into();
                    }
                    if pending_manual_auth {
                        pending_manual_auth = false;
                        let _ = self.notif_tx.send(DiscordNotification::AuthStatusChanged {
                            toast: Some((
                                "Discord Disconnected".into(),
                                "Make sure the Discord desktop app is running and try again.".into(),
                            )),
                        });
                    }
                }
            }

            let delay_secs = if consecutive_failures < 30 { 1 } else { 5 };
            tokio::select! {
                _ = self.wake_notify.notified() => {}
                maybe = action_rx.recv() => {
                    match maybe {
                        Some(IpcAction::AuthorizeNow) => {
                            pending_manual_auth = true;
                        }
                        Some(IpcAction::Reconnect) => {}
                        None => return,
                        _ => {}
                    }
                }
                _ = tokio::time::sleep(Duration::from_secs(delay_secs)) => {}
            }
        }
    }

    async fn run_connected_session(
        &self,
        mut transport: IpcTransport,
        action_rx: &mut mpsc::UnboundedReceiver<IpcAction>,
        pending_manual_auth: &mut bool,
    ) -> Result<(), String> {
        // Send Opcode 0 Handshake
        let client_id = self.config_snapshot().client_id.trim().to_string();
        transport
            .send_packet(0, &json!({ "v": 1, "client_id": client_id }))
            .await?;

        let mut pending: HashMap<String, PendingKind> = HashMap::new();
        let mut subscribed_voice_channel: Option<String> = None;
        let mut notif_reauth_attempted = false;

        // Channel for async HTTP token exchanges (code -> token, refresh_token -> token) to feed back into IPC
        let (internal_tx, mut internal_rx) = mpsc::unbounded_channel::<InternalIpcMsg>();

        loop {
            tokio::select! {
                pkt = transport.recv_packet() => {
                    let (op, payload) = pkt?;
                    match op {
                        2 => {
                            let msg = payload.get("message").and_then(|v| v.as_str()).unwrap_or("closed");
                            return Err(format!("Discord closed IPC (op=2): {msg}"));
                        }
                        3 => {
                            // Ping -> Pong
                            let _ = transport.send_packet(4, &payload).await;
                        }
                        _ => {
                            self.handle_ipc_payload(
                                &mut transport,
                                payload,
                                &mut pending,
                                &mut subscribed_voice_channel,
                                &mut notif_reauth_attempted,
                                pending_manual_auth,
                                &internal_tx,
                            ).await?;
                        }
                    }
                }

                maybe_internal = internal_rx.recv() => {
                    if let Some(msg) = maybe_internal {
                        match msg {
                            InternalIpcMsg::AuthenticateWithToken { access_token, manual } => {
                                {
                                    let mut st = self.state.write().unwrap();
                                    st.status_message = "Authenticating with Discord…".into();
                                }
                                send_frame(
                                    &mut transport,
                                    &mut pending,
                                    "AUTHENTICATE",
                                    Some(json!({ "access_token": access_token })),
                                    None,
                                    PendingKind::Authenticate { allow_fallback: !manual },
                                ).await?;
                            }
                            InternalIpcMsg::RunAuthorize { manual } => {
                                let cfg = self.config_snapshot();
                                if cfg.client_id.trim().is_empty() || cfg.client_secret.trim().is_empty() {
                                    {
                                        let mut st = self.state.write().unwrap();
                                        st.authorizing = false;
                                        st.status_message = "Client ID and Client Secret are required.".into();
                                    }
                                    let _ = self.notif_tx.send(DiscordNotification::AuthStatusChanged {
                                        toast: if manual {
                                            Some(("Credentials Required".into(), "Enter both Client ID and Client Secret first.".into()))
                                        } else {
                                            None
                                        },
                                    });
                                } else {
                                    {
                                        let mut st = self.state.write().unwrap();
                                        st.authorizing = true;
                                        st.status_message = "Waiting for approval in Discord desktop app…".into();
                                    }
                                    let _ = self.notif_tx.send(DiscordNotification::AuthStatusChanged { toast: None });
                                    send_frame(
                                        &mut transport,
                                        &mut pending,
                                        "AUTHORIZE",
                                        Some(json!({
                                            "client_id": cfg.client_id.trim(),
                                            "scopes": [
                                                "rpc",
                                                "rpc.notifications.read",
                                                "rpc.voice.read",
                                                "rpc.voice.write",
                                                "messages.read",
                                                "guilds"
                                            ]
                                        })),
                                        None,
                                        PendingKind::Authorize { manual },
                                    ).await?;
                                }
                            }
                            InternalIpcMsg::AuthFailed { title, body, manual } => {
                                {
                                    let mut st = self.state.write().unwrap();
                                    st.authorizing = false;
                                    st.status_message = body.clone();
                                }
                                let _ = self.notif_tx.send(DiscordNotification::AuthStatusChanged {
                                    toast: if manual { Some((title, body)) } else { None },
                                });
                            }
                        }
                    }
                }

                maybe_act = action_rx.recv() => {
                    match maybe_act {
                        None => return Ok(()),
                        Some(IpcAction::Reconnect) => {
                            return Ok(());
                        }
                        Some(IpcAction::AuthorizeNow) => {
                            let cfg = self.config_snapshot();
                            if cfg.client_id.trim().is_empty() || cfg.client_secret.trim().is_empty() {
                                let _ = self.notif_tx.send(DiscordNotification::AuthStatusChanged {
                                    toast: Some((
                                        "Credentials Required".into(),
                                        "Please enter both Client ID and Client Secret first.".into(),
                                    )),
                                });
                            } else if self.state.read().unwrap().authenticated {
                                // Discord IPC rejects AUTHORIZE on an already-authenticated socket
                                // with "Already authenticated" — drop & reconnect with a fresh IPC
                                // session and trigger AUTHORIZE immediately on READY.
                                *pending_manual_auth = true;
                                return Ok(());
                            } else {
                                let _ = internal_tx.send(InternalIpcMsg::RunAuthorize { manual: true });
                            }
                        }
                        Some(IpcAction::SendRaw { cmd, args, evt, kind }) => {
                            send_frame(&mut transport, &mut pending, &cmd, args, evt.as_deref(), kind).await?;
                        }
                        Some(IpcAction::PlaySoundboard { slot, sound_id, guild_id }) => {
                            send_frame(
                                &mut transport,
                                &mut pending,
                                "GET_SELECTED_VOICE_CHANNEL",
                                None,
                                None,
                                PendingKind::PlaySoundboardVoiceCheck {
                                    slot,
                                    sound_id,
                                    guild_id,
                                },
                            ).await?;
                        }
                        Some(IpcAction::SetVideoEnabled { slot, .. }) => {
                            let in_voice = self.state.read().unwrap().active_voice_channel_id.is_some();
                            if !in_voice {
                                let _ = self.notif_tx.send(DiscordNotification::ActionFeedback {
                                    slot,
                                    label: "Join Voice First".into(),
                                });
                            } else {
                                send_frame(
                                    &mut transport,
                                    &mut pending,
                                    "TOGGLE_VIDEO",
                                    None,
                                    None,
                                    PendingKind::ToggleMediaResult { slot, kind: "video" },
                                ).await?;
                            }
                        }
                        Some(IpcAction::ToggleScreenShare { slot }) => {
                            let in_voice = self.state.read().unwrap().active_voice_channel_id.is_some();
                            if !in_voice {
                                let _ = self.notif_tx.send(DiscordNotification::ActionFeedback {
                                    slot,
                                    label: "Join Voice First".into(),
                                });
                            } else {
                                send_frame(
                                    &mut transport,
                                    &mut pending,
                                    "TOGGLE_SCREENSHARE",
                                    None,
                                    None,
                                    PendingKind::ToggleMediaResult { slot, kind: "screenshare" },
                                ).await?;
                            }
                        }
                        Some(IpcAction::RefreshGuildStats { guild_id }) => {
                            send_frame(
                                &mut transport,
                                &mut pending,
                                "GET_CHANNELS",
                                Some(json!({ "guild_id": guild_id })),
                                None,
                                PendingKind::GetChannels {
                                    guild_id,
                                    update_stats: true,
                                },
                            ).await?;
                        }
                        Some(IpcAction::SelectGuild { .. }) => {
                            // Official IPC navigates guilds via discord:///channels/{guild_id} in main.rs
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_ipc_payload(
        &self,
        transport: &mut IpcTransport,
        payload: Value,
        pending: &mut HashMap<String, PendingKind>,
        subscribed_voice_channel: &mut Option<String>,
        notif_reauth_attempted: &mut bool,
        pending_manual_auth: &mut bool,
        internal_tx: &mpsc::UnboundedSender<InternalIpcMsg>,
    ) -> Result<(), String> {
        let cmd = payload.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
        let evt = payload.get("evt").and_then(|v| v.as_str()).unwrap_or("");
        let nonce = payload.get("nonce").and_then(|v| v.as_str()).map(|s| s.to_string());
        let data = payload.get("data").cloned().unwrap_or(Value::Null);

        // 1. READY dispatch after handshake
        if cmd == "DISPATCH" && evt == "READY" {
            if let Some(u) = data.get("user") {
                let mut st = self.state.write().unwrap();
                st.user = parse_user(u);
            }
            let cfg = self.config_snapshot();
            if *pending_manual_auth {
                *pending_manual_auth = false;
                let _ = internal_tx.send(InternalIpcMsg::RunAuthorize { manual: true });
            } else if !cfg.access_token.trim().is_empty() {
                let _ = internal_tx.send(InternalIpcMsg::AuthenticateWithToken {
                    access_token: cfg.access_token.trim().to_string(),
                    manual: false,
                });
            } else if !cfg.refresh_token.trim().is_empty()
                && !cfg.client_id.trim().is_empty()
                && !cfg.client_secret.trim().is_empty()
            {
                self.spawn_refresh_token(internal_tx.clone());
            } else if !cfg.client_id.trim().is_empty() && !cfg.client_secret.trim().is_empty() {
                let _ = internal_tx.send(InternalIpcMsg::RunAuthorize { manual: false });
            } else {
                let mut st = self.state.write().unwrap();
                st.status_message = "Connected to Discord · Enter Client Secret and click Authorize.".into();
                let _ = self.notif_tx.send(DiscordNotification::AuthStatusChanged { toast: None });
            }
            return Ok(());
        }

        // 2. Pending nonce responses
        if let Some(n) = nonce {
            if let Some(kind) = pending.remove(&n) {
                let is_err = evt == "ERROR";
                match kind {
                    PendingKind::Ignore => {}

                    PendingKind::Authenticate { allow_fallback } => {
                        if is_err {
                            {
                                let mut st = self.state.write().unwrap();
                                st.authenticated = false;
                                st.authorizing = false;
                            }
                            {
                                let mut cfg = self.config.write().unwrap();
                                cfg.access_token.clear();
                                save_config(&self.data_dir, &cfg);
                            }
                            let cfg = self.config_snapshot();
                            if allow_fallback
                                && !cfg.refresh_token.trim().is_empty()
                                && !cfg.client_id.trim().is_empty()
                                && !cfg.client_secret.trim().is_empty()
                            {
                                self.spawn_refresh_token(internal_tx.clone());
                            } else if allow_fallback
                                && !cfg.client_id.trim().is_empty()
                                && !cfg.client_secret.trim().is_empty()
                            {
                                let _ = internal_tx.send(InternalIpcMsg::RunAuthorize { manual: false });
                            } else {
                                let msg = data
                                    .get("message")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("Authentication failed")
                                    .to_string();
                                {
                                    let mut st = self.state.write().unwrap();
                                    st.status_message = format!("Auth failed: {msg}");
                                }
                                let _ = self.notif_tx.send(DiscordNotification::AuthStatusChanged {
                                    toast: if !allow_fallback {
                                        Some(("Discord Authentication Failed".into(), msg))
                                    } else {
                                        None
                                    },
                                });
                            }
                        } else {
                            let user_display = {
                                let mut st = self.state.write().unwrap();
                                st.authenticated = true;
                                st.authorizing = false;
                                st.client_label = "Discord IPC".into();
                                if let Some(u) = data.get("user") {
                                    st.user = parse_user(u);
                                }
                                let name = st.user.display_name().to_string();
                                st.status_message = format!("Connected & Authorized as {name}");
                                name
                            };
                            let _ = self
                                .notif_tx
                                .send(DiscordNotification::ConnectionChanged(true));
                            let _ = self.notif_tx.send(DiscordNotification::AuthStatusChanged {
                                toast: if !allow_fallback {
                                    Some((
                                        "Discord Authorized".into(),
                                        format!("Connected as {user_display}."),
                                    ))
                                } else {
                                    None
                                },
                            });

                            // Subscribe to global events & hydrate initial state
                            send_frame(transport, pending, "SUBSCRIBE", None, Some("VOICE_SETTINGS_UPDATE"), PendingKind::Ignore).await?;
                            send_frame(transport, pending, "SUBSCRIBE", None, Some("VOICE_CHANNEL_SELECT"), PendingKind::Ignore).await?;
                            send_frame(transport, pending, "SUBSCRIBE", None, Some("NOTIFICATION_CREATE"), PendingKind::SubscribeNotification).await?;
                            send_frame(transport, pending, "GET_VOICE_SETTINGS", None, None, PendingKind::GetVoiceSettings).await?;
                            send_frame(transport, pending, "GET_SELECTED_VOICE_CHANNEL", None, None, PendingKind::GetSelectedVoiceChannel).await?;
                            send_frame(transport, pending, "GET_GUILDS", None, None, PendingKind::GetGuilds).await?;
                        }
                    }

                    PendingKind::Authorize { manual } => {
                        let code = if is_err {
                            None
                        } else {
                            data.get("code").and_then(|v| v.as_str()).map(|s| s.to_string())
                        };
                        if let Some(code) = code {
                            {
                                let mut st = self.state.write().unwrap();
                                st.status_message = "Exchanging authorization code for token…".into();
                            }
                            let _ = self.notif_tx.send(DiscordNotification::AuthStatusChanged { toast: None });
                            self.spawn_code_exchange(code, manual, internal_tx.clone());
                        } else {
                            let msg = data
                                .get("message")
                                .and_then(|v| v.as_str())
                                .unwrap_or("Authorization denied or invalid Client ID.")
                                .to_string();
                            let _ = internal_tx.send(InternalIpcMsg::AuthFailed {
                                title: "Discord Authorization Failed".into(),
                                body: msg,
                                manual,
                            });
                        }
                    }

                    PendingKind::SubscribeNotification => {
                        if is_err && !*notif_reauth_attempted {
                            *notif_reauth_attempted = true;
                            let cfg = self.config_snapshot();
                            if !cfg.client_id.trim().is_empty() && !cfg.client_secret.trim().is_empty() {
                                let _ = internal_tx.send(InternalIpcMsg::RunAuthorize { manual: false });
                            }
                        }
                    }

                    PendingKind::GetVoiceSettings => {
                        if !is_err {
                            self.apply_voice_settings(&data);
                        }
                    }

                    PendingKind::GetSelectedVoiceChannel => {
                        if !is_err {
                            self.apply_selected_voice_channel(
                                transport,
                                pending,
                                subscribed_voice_channel,
                                &data,
                            )
                            .await?;
                        }
                    }

                    PendingKind::GetGuilds => {
                        if !is_err {
                            if let Some(arr) = data.get("guilds").and_then(|v| v.as_array()) {
                                let mut guilds: Vec<GuildInfo> = arr
                                    .iter()
                                    .filter_map(|g| {
                                        let id = g.get("id")?.as_str()?.to_string();
                                        let name = g
                                            .get("name")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("Server")
                                            .to_string();
                                        let icon_url = g
                                            .get("icon_url")
                                            .and_then(|v| v.as_str())
                                            .filter(|s| !s.is_empty())
                                            .map(normalize_discord_cdn_image_url)
                                            .or_else(|| {
                                                g.get("icon")
                                                    .and_then(|v| v.as_str())
                                                    .filter(|s| !s.is_empty())
                                                    .map(|h| {
                                                        format!("https://cdn.discordapp.com/icons/{id}/{h}.png?size=128")
                                                    })
                                            });
                                        Some(GuildInfo { id, name, icon_url })
                                    })
                                    .collect();
                                guilds.sort_by_key(|g| g.name.to_lowercase());
                                {
                                    let mut st = self.state.write().unwrap();
                                    st.guilds = guilds;
                                }
                                let _ = self.notif_tx.send(DiscordNotification::ListsChanged);
                            }
                        }
                    }

                    PendingKind::GetChannels {
                        guild_id,
                        update_stats,
                    } => {
                        if !is_err {
                            if let Some(arr) = data.get("channels").and_then(|v| v.as_array()) {
                                let mut channels = Vec::new();
                                let mut voice_count: u32 = 0;
                                let mut mention_sum: u32 = 0;
                                let mut unread_ch_count: u32 = 0;
                                for ch in arr {
                                    if let Some(id) = ch.get("id").and_then(|v| v.as_str()) {
                                        let name = ch
                                            .get("name")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("channel")
                                            .to_string();
                                        let kind = ch.get("type").and_then(|v| v.as_u64()).unwrap_or(0);
                                        channels.push(ChannelInfo {
                                            id: id.to_string(),
                                            name,
                                            kind,
                                        });
                                    }
                                    if let Some(vs) = ch.get("voice_states").and_then(|v| v.as_array()) {
                                        voice_count += vs.len() as u32;
                                    }
                                    let mentions = ch
                                        .get("mention_count")
                                        .and_then(|v| v.as_u64())
                                        .or_else(|| ch.get("unread_count").and_then(|v| v.as_u64()))
                                        .unwrap_or(0) as u32;
                                    if mentions > 0 {
                                        mention_sum = mention_sum.saturating_add(mentions);
                                    } else if ch.get("unread").and_then(|v| v.as_bool()).unwrap_or(false) {
                                        unread_ch_count = unread_ch_count.saturating_add(1);
                                    }
                                }
                                channels.sort_by_key(|c| c.name.to_lowercase());
                                let stats_persist = {
                                    let mut st = self.state.write().unwrap();
                                    st.guild_channels.insert(guild_id.clone(), channels);
                                    if update_stats {
                                        st.server_unreads.insert(guild_id.clone(), mention_sum);
                                        st.server_unread_channels
                                            .insert(guild_id.clone(), unread_ch_count);
                                        Some(ServerStatsPersist {
                                            unreads: st.server_unreads.clone(),
                                            unread_channels: st.server_unread_channels.clone(),
                                            online: st.server_online.clone(),
                                        })
                                    } else {
                                        None
                                    }
                                };
                                if let Some(persist) = stats_persist {
                                    save_server_stats(&self.data_dir, &persist);
                                }
                                let _ = self.notif_tx.send(DiscordNotification::ListsChanged);
                                if update_stats {
                                    self.spawn_widget_presence_fetch(guild_id, voice_count);
                                }
                            }
                        }
                    }

                    PendingKind::GetSoundboardSounds { guild_id } => {
                        if is_err {
                            {
                                let mut st = self.state.write().unwrap();
                                st.soundboard_rpc_unsupported = true;
                            }
                            let _ = self.notif_tx.send(DiscordNotification::ListsChanged);
                        } else {
                            let parsed = extract_soundboard_sounds(&data);
                            {
                                let mut st = self.state.write().unwrap();
                                st.soundboard_rpc_unsupported = false;
                                st.guild_sounds.insert(guild_id, parsed);
                            }
                            let _ = self.notif_tx.send(DiscordNotification::ListsChanged);
                        }
                    }

                    PendingKind::PlaySoundboardVoiceCheck {
                        slot,
                        sound_id,
                        guild_id,
                    } => {
                        let channel_id = data
                            .as_object()
                            .and_then(|m| m.get("id"))
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                        let Some(channel_id) = channel_id else {
                            let _ = self.notif_tx.send(DiscordNotification::SoundboardFeedback {
                                slot,
                                ok: false,
                                label: Some("Join Voice First".into()),
                            });
                            return Ok(());
                        };

                        let maybe_meta = self.state.read().unwrap().find_sound(&guild_id, &sound_id);
                        if maybe_meta.is_none() && !guild_id.is_empty() {
                            send_frame(
                                transport,
                                pending,
                                "GET_SOUNDBOARD_SOUNDS",
                                Some(json!({ "guild_id": guild_id })),
                                None,
                                PendingKind::PlaySoundboardHydrate {
                                    slot,
                                    sound_id,
                                    channel_id,
                                },
                            )
                            .await?;
                        } else {
                            let src_guild = maybe_meta.and_then(|m| m.source_guild_id);
                            let mut args = serde_json::Map::new();
                            args.insert("sound_id".into(), json!(sound_id));
                            args.insert("channel_id".into(), json!(channel_id));
                            if let Some(sg) = src_guild.filter(|s| !s.is_empty()) {
                                args.insert("source_guild_id".into(), json!(sg));
                                args.insert("guild_id".into(), json!(sg));
                            }
                            send_frame(
                                transport,
                                pending,
                                "PLAY_SOUNDBOARD_SOUND",
                                Some(Value::Object(args)),
                                None,
                                PendingKind::PlaySoundboardResult { slot },
                            )
                            .await?;
                        }
                    }

                    PendingKind::PlaySoundboardHydrate {
                        slot,
                        sound_id,
                        channel_id,
                    } => {
                        let sounds = extract_soundboard_sounds(&data);
                        let src_guild = sounds
                            .iter()
                            .find(|s| s.sound_id == sound_id)
                            .and_then(|s| s.source_guild_id.clone());
                        let mut args = serde_json::Map::new();
                        args.insert("sound_id".into(), json!(sound_id));
                        args.insert("channel_id".into(), json!(channel_id));
                        if let Some(sg) = src_guild.filter(|s| !s.is_empty()) {
                            args.insert("source_guild_id".into(), json!(sg));
                            args.insert("guild_id".into(), json!(sg));
                        }
                        send_frame(
                            transport,
                            pending,
                            "PLAY_SOUNDBOARD_SOUND",
                            Some(Value::Object(args)),
                            None,
                            PendingKind::PlaySoundboardResult { slot },
                        )
                        .await?;
                    }

                    PendingKind::PlaySoundboardResult { slot } => {
                        if is_err {
                            let msg = data
                                .get("message")
                                .and_then(|v| v.as_str())
                                .unwrap_or("Play Failed")
                                .to_lowercase();
                            let label = if msg.contains("unknown") && msg.contains("command") {
                                self.state.write().unwrap().soundboard_rpc_unsupported = true;
                                "RPC Unsupported"
                            } else {
                                "Play Failed"
                            };
                            let _ = self.notif_tx.send(DiscordNotification::SoundboardFeedback {
                                slot,
                                ok: false,
                                label: Some(label.into()),
                            });
                        } else {
                            let _ = self.notif_tx.send(DiscordNotification::SoundboardFeedback {
                                slot,
                                ok: true,
                                label: None,
                            });
                        }
                    }

                    PendingKind::ToggleMediaResult { slot, kind } => {
                        if is_err {
                            let msg = data
                                .get("message")
                                .and_then(|v| v.as_str())
                                .unwrap_or("Restricted");
                            eprintln!("[ballista-discord] Official IPC {kind} command rejected: {msg}");
                            let _ = self.notif_tx.send(DiscordNotification::ActionFeedback {
                                slot,
                                label: "Partner RPC Only".into(),
                            });
                        } else {
                            send_frame(
                                transport,
                                pending,
                                "GET_SELECTED_VOICE_CHANNEL",
                                None,
                                None,
                                PendingKind::GetSelectedVoiceChannel,
                            )
                            .await?;
                        }
                    }
                }
            }
        }

        // 3. Asynchronous DISPATCH events
        if cmd == "DISPATCH" && !evt.is_empty() {
            match evt {
                "VOICE_SETTINGS_UPDATE" => {
                    self.apply_voice_settings(&data);
                }
                "VOICE_CHANNEL_SELECT" => {
                    let ch_id = data
                        .get("channel_id")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    let g_id = data
                        .get("guild_id")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    self.sync_voice_channel_subscriptions(
                        transport,
                        pending,
                        subscribed_voice_channel,
                        ch_id.clone(),
                    )
                    .await?;
                    {
                        let mut st = self.state.write().unwrap();
                        st.active_voice_channel_id = ch_id.clone();
                        st.active_voice_guild_id = g_id;
                        if ch_id.is_none() {
                            st.active_voice_channel_name.clear();
                            st.participants.clear();
                            st.speaking_users.clear();
                            st.video_enabled = false;
                            st.screen_sharing = false;
                        }
                    }
                    let _ = self.notif_tx.send(DiscordNotification::VoiceChannelChanged);
                    if ch_id.is_some() {
                        send_frame(
                            transport,
                            pending,
                            "GET_SELECTED_VOICE_CHANNEL",
                            None,
                            None,
                            PendingKind::GetSelectedVoiceChannel,
                        )
                        .await?;
                    }
                }
                "VOICE_STATE_CREATE" | "VOICE_STATE_UPDATE" | "VOICE_STATE_DELETE" => {
                    send_frame(
                        transport,
                        pending,
                        "GET_SELECTED_VOICE_CHANNEL",
                        None,
                        None,
                        PendingKind::GetSelectedVoiceChannel,
                    )
                    .await?;
                }
                "SPEAKING_START" => {
                    if let Some(uid) = data.get("user_id").and_then(|v| v.as_str()) {
                        let changed = self.state.write().unwrap().speaking_users.insert(uid.to_string());
                        if changed {
                            let _ = self.notif_tx.send(DiscordNotification::SpeakingChanged);
                        }
                    }
                }
                "SPEAKING_STOP" => {
                    if let Some(uid) = data.get("user_id").and_then(|v| v.as_str()) {
                        let changed = self.state.write().unwrap().speaking_users.remove(uid);
                        if changed {
                            let _ = self.notif_tx.send(DiscordNotification::SpeakingChanged);
                        }
                    }
                }
                "SPEAKING" => {
                    if let Some(uid) = data.get("user_id").and_then(|v| v.as_str()) {
                        let speaking = data.get("speaking").and_then(|v| v.as_bool()).unwrap_or(false);
                        let changed = {
                            let mut st = self.state.write().unwrap();
                            if speaking {
                                st.speaking_users.insert(uid.to_string())
                            } else {
                                st.speaking_users.remove(uid)
                            }
                        };
                        if changed {
                            let _ = self.notif_tx.send(DiscordNotification::SpeakingChanged);
                        }
                    }
                }
                "NOTIFICATION_CREATE" => {
                    self.handle_notification_create(&data);
                }
                "MESSAGE_CREATE" => {
                    self.handle_message_create(&data);
                }
                _ => {}
            }
        }

        Ok(())
    }

    fn apply_voice_settings(&self, data: &Value) {
        let (mute_changed, deaf_changed, mode_changed) = {
            let mut st = self.state.write().unwrap();
            let old_mute = st.mute;
            let old_deaf = st.deaf;
            let old_mode = st.input_mode.clone();

            if let Some(m) = data.get("mute").and_then(|v| v.as_bool()) {
                st.mute = m;
            }
            if let Some(d) = data.get("deaf").and_then(|v| v.as_bool()) {
                st.deaf = d;
            }
            if let Some(mt) = data
                .get("mode")
                .and_then(|m| m.get("type"))
                .and_then(|v| v.as_str())
            {
                st.input_mode = mt.to_string();
            }
            if let Some(iv) = data
                .get("input")
                .and_then(|i| i.get("volume"))
                .and_then(|v| v.as_f64())
            {
                st.input_volume = iv.clamp(0.0, 100.0);
            }
            if let Some(ov) = data
                .get("output")
                .and_then(|o| o.get("volume"))
                .and_then(|v| v.as_f64())
            {
                st.output_volume = ov.clamp(0.0, 200.0);
            }

            (
                st.mute != old_mute,
                st.deaf != old_deaf,
                st.input_mode != old_mode,
            )
        };
        let _ = self.notif_tx.send(DiscordNotification::VoiceSettingsChanged {
            mute_changed,
            deaf_changed,
            mode_changed,
        });
    }

    async fn apply_selected_voice_channel(
        &self,
        transport: &mut IpcTransport,
        pending: &mut HashMap<String, PendingKind>,
        subscribed_voice_channel: &mut Option<String>,
        data: &Value,
    ) -> Result<(), String> {
        let ch_id = data
            .as_object()
            .and_then(|m| m.get("id"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let g_id = data
            .as_object()
            .and_then(|m| m.get("guild_id"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let ch_name = data
            .as_object()
            .and_then(|m| m.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        self.sync_voice_channel_subscriptions(
            transport,
            pending,
            subscribed_voice_channel,
            ch_id.clone(),
        )
        .await?;

        let my_uid = self.state.read().unwrap().user.id.clone();
        let mut parsed_participants = Vec::new();
        let mut my_video_opt: Option<bool> = None;
        let mut my_stream_opt: Option<bool> = None;
        if let Some(vs_arr) = data
            .as_object()
            .and_then(|m| m.get("voice_states"))
            .and_then(|v| v.as_array())
        {
            for vs in vs_arr {
                let Some(user) = vs.get("user") else {
                    continue;
                };
                let Some(uid) = user.get("id").and_then(|v| v.as_str()) else {
                    continue;
                };
                if !my_uid.is_empty() && uid == my_uid {
                    let vs_inner = vs.get("voice_state");
                    my_video_opt = vs_inner
                        .and_then(|v| v.get("self_video"))
                        .and_then(|v| v.as_bool())
                        .or_else(|| vs.get("self_video").and_then(|v| v.as_bool()));
                    my_stream_opt = vs_inner
                        .and_then(|v| v.get("self_stream"))
                        .and_then(|v| v.as_bool())
                        .or_else(|| vs.get("self_stream").and_then(|v| v.as_bool()));
                    continue;
                }
                let username = user
                    .get("username")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Unknown")
                    .to_string();
                let display_name = user
                    .get("global_name")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .or_else(|| vs.get("nick").and_then(|v| v.as_str()).filter(|s| !s.is_empty()))
                    .unwrap_or(&username)
                    .to_string();
                let avatar_hash = user
                    .get("avatar")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                let is_bot = user.get("bot").and_then(|v| v.as_bool()).unwrap_or(false);
                let suppressed = vs
                    .get("voice_state")
                    .and_then(|v| v.get("suppress"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let volume = vs
                    .get("volume")
                    .and_then(|v| v.as_f64())
                    .map(|v| v.round().clamp(0.0, 200.0) as u32)
                    .unwrap_or(100);
                let mute = vs.get("mute").and_then(|v| v.as_bool()).unwrap_or(false);

                self.cached_avatar_path(uid, avatar_hash.as_deref(), None);

                parsed_participants.push(CallParticipant {
                    user_id: uid.to_string(),
                    username,
                    display_name,
                    avatar_hash,
                    volume,
                    mute,
                    is_bot,
                    suppressed,
                });
            }
        }

        let (ch_changed, parts_changed, video_changed, stream_changed) = {
            let mut st = self.state.write().unwrap();
            let ch_changed = st.active_voice_channel_id != ch_id;
            let parts_changed = st.participants != parsed_participants;
            let prev_video = st.video_enabled;
            let prev_stream = st.screen_sharing;
            st.active_voice_channel_id = ch_id.clone();
            st.active_voice_guild_id = g_id;
            st.active_voice_channel_name = ch_name;
            st.participants = parsed_participants;
            if ch_id.is_none() {
                st.speaking_users.clear();
                st.video_enabled = false;
                st.screen_sharing = false;
            } else {
                if let Some(v) = my_video_opt {
                    st.video_enabled = v;
                }
                if let Some(s) = my_stream_opt {
                    st.screen_sharing = s;
                }
            }
            (
                ch_changed,
                parts_changed,
                st.video_enabled != prev_video,
                st.screen_sharing != prev_stream,
            )
        };

        if ch_changed {
            let _ = self.notif_tx.send(DiscordNotification::VoiceChannelChanged);
        }
        if parts_changed || ch_changed {
            let _ = self.notif_tx.send(DiscordNotification::ParticipantsChanged);
        }
        if video_changed || stream_changed {
            let _ = self.notif_tx.send(DiscordNotification::MediaStreamChanged {
                video_changed,
                screen_share_changed: stream_changed,
            });
        }
        Ok(())
    }

    async fn sync_voice_channel_subscriptions(
        &self,
        transport: &mut IpcTransport,
        pending: &mut HashMap<String, PendingKind>,
        subscribed: &mut Option<String>,
        target: Option<String>,
    ) -> Result<(), String> {
        if *subscribed == target {
            return Ok(());
        }
        if let Some(old_cid) = subscribed.take() {
            let args = json!({ "channel_id": old_cid });
            for ev in [
                "VOICE_STATE_CREATE",
                "VOICE_STATE_UPDATE",
                "VOICE_STATE_DELETE",
                "SPEAKING_START",
                "SPEAKING_STOP",
            ] {
                send_frame(transport, pending, "UNSUBSCRIBE", Some(args.clone()), Some(ev), PendingKind::Ignore).await?;
            }
        }
        if let Some(new_cid) = target {
            let args = json!({ "channel_id": new_cid });
            for ev in [
                "VOICE_STATE_CREATE",
                "VOICE_STATE_UPDATE",
                "VOICE_STATE_DELETE",
                "SPEAKING_START",
                "SPEAKING_STOP",
            ] {
                send_frame(transport, pending, "SUBSCRIBE", Some(args.clone()), Some(ev), PendingKind::Ignore).await?;
            }
            *subscribed = Some(new_cid);
        }
        Ok(())
    }

    fn handle_notification_create(&self, data: &Value) {
        let Some(channel_id) = data
            .get("channel_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
        else {
            // Ignore non-channel system/client notifications (prevents ghost badges that jump to Online Friends)
            return;
        };
        let message = data.get("message").unwrap_or(&Value::Null);
        let author = message.get("author").unwrap_or(&Value::Null);
        let my_uid = self.state.read().unwrap().user.id.clone();

        let mut author_id = author
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let icon_url = data
            .get("icon_url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        if author_id.is_none() {
            if let Some(ref u) = icon_url {
                let parts: Vec<&str> = u.split('/').collect();
                if let Some(pos) = parts.iter().position(|p| *p == "avatars") {
                    if let Some(aid) = parts.get(pos + 1).filter(|s| !s.is_empty()) {
                        author_id = Some((*aid).to_string());
                    }
                }
            }
        }
        let Some(author_id) = author_id else {
            // Ignore system notifications with no real sender ID (prevents generic Discord logo false positives)
            return;
        };
        if !my_uid.is_empty() && author_id == my_uid {
            return;
        }

        let guild_id = message
            .get("guild_id")
            .and_then(|v| v.as_str())
            .or_else(|| data.get("guild_id").and_then(|v| v.as_str()))
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let avatar_hash = author
            .get("avatar")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let username = author
            .get("global_name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| author.get("username").and_then(|v| v.as_str()))
            .or_else(|| data.get("title").and_then(|v| v.as_str()))
            .unwrap_or("Notification")
            .to_string();

        let (snapshot, stats_persist) = {
            let mut st = self.state.write().unwrap();
            if let Some(existing) = st
                .unread_notifications
                .iter_mut()
                .find(|n| n.author_id == author_id && n.channel_id.as_deref() == Some(channel_id.as_str()))
            {
                existing.count = existing.count.saturating_add(1);
                if guild_id.is_some() {
                    existing.guild_id = guild_id.clone();
                }
            } else {
                st.unread_notifications.insert(
                    0,
                    UnreadNotification {
                        author_id: author_id.clone(),
                        channel_id: Some(channel_id),
                        guild_id: guild_id.clone(),
                        username,
                        avatar_hash: avatar_hash.clone(),
                        icon_url: icon_url.clone(),
                        count: 1,
                    },
                );
                st.unread_notifications.truncate(25);
            }
            let sp = if let Some(ref gid) = guild_id {
                let entry = st.server_unreads.entry(gid.clone()).or_insert(0);
                *entry = entry.saturating_add(1);
                Some(ServerStatsPersist {
                    unreads: st.server_unreads.clone(),
                    unread_channels: st.server_unread_channels.clone(),
                    online: st.server_online.clone(),
                })
            } else {
                None
            };
            (st.unread_notifications.clone(), sp)
        };
        save_unread_notifications(&self.data_dir, &snapshot);
        if let Some(persist) = stats_persist {
            save_server_stats(&self.data_dir, &persist);
            let _ = self.notif_tx.send(DiscordNotification::ServerStatsChanged);
        }
        self.cached_avatar_path(&author_id, avatar_hash.as_deref(), icon_url.as_deref());
        let _ = self.notif_tx.send(DiscordNotification::NotificationReceived);
    }

    fn handle_message_create(&self, data: &Value) {
        let guild_id = data
            .get("guild_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());

        let my_uid = self.state.read().unwrap().user.id.clone();
        let author = data.get("author").unwrap_or(&Value::Null);
        let Some(author_id) = author
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        if !my_uid.is_empty() && author_id == my_uid {
            return;
        }
        let Some(channel_id) = data
            .get("channel_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
        else {
            return;
        };

        // Only treat as a notification/mention if it's a DM (no guild_id) or explicitly mentions the current user
        let is_dm = guild_id.is_none();
        let directly_mentioned = !my_uid.is_empty()
            && data
                .get("mentions")
                .and_then(|v| v.as_array())
                .is_some_and(|arr| {
                    arr.iter()
                        .any(|m| m.get("id").and_then(|x| x.as_str()) == Some(my_uid.as_str()))
                });

        // Track guild mention counter ONLY when actually mentioned (never inflate on every guild message)
        if let Some(ref gid) = guild_id {
            if directly_mentioned {
                let persist = {
                    let mut st = self.state.write().unwrap();
                    let entry = st.server_unreads.entry(gid.clone()).or_insert(0);
                    *entry = entry.saturating_add(1);
                    ServerStatsPersist {
                        unreads: st.server_unreads.clone(),
                        unread_channels: st.server_unread_channels.clone(),
                        online: st.server_online.clone(),
                    }
                };
                save_server_stats(&self.data_dir, &persist);
                let _ = self.notif_tx.send(DiscordNotification::ServerStatsChanged);
            }
        }
        if !is_dm && !directly_mentioned {
            return;
        }

        let avatar_hash = author
            .get("avatar")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let username = author
            .get("global_name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| author.get("username").and_then(|v| v.as_str()))
            .unwrap_or("Unknown")
            .to_string();

        let snapshot = {
            let mut st = self.state.write().unwrap();
            if let Some(existing) = st
                .unread_notifications
                .iter_mut()
                .find(|n| n.author_id == author_id && n.channel_id.as_deref() == Some(channel_id.as_str()))
            {
                existing.count = existing.count.saturating_add(1);
                if guild_id.is_some() {
                    existing.guild_id = guild_id.clone();
                }
            } else {
                st.unread_notifications.insert(
                    0,
                    UnreadNotification {
                        author_id: author_id.to_string(),
                        channel_id: Some(channel_id),
                        guild_id,
                        username,
                        avatar_hash: avatar_hash.clone(),
                        icon_url: None,
                        count: 1,
                    },
                );
                st.unread_notifications.truncate(25);
            }
            st.unread_notifications.clone()
        };
        save_unread_notifications(&self.data_dir, &snapshot);
        self.cached_avatar_path(author_id, avatar_hash.as_deref(), None);
        let _ = self.notif_tx.send(DiscordNotification::NotificationReceived);
    }

    fn spawn_widget_presence_fetch(&self, guild_id: String, voice_fallback: u32) {
        let http = self.http.clone();
        let state = self.state.clone();
        let data_dir = self.data_dir.clone();
        let notif_tx = self.notif_tx.clone();
        let access_token = self.config_snapshot().access_token.trim().to_string();
        let last_me_fetch = self.last_me_guilds_fetch.clone();
        tokio::spawn(async move {
            let mut active_users: u32 = 0;
            let mut batch_online_updates: Vec<(String, u32)> = Vec::new();

            if !access_token.is_empty() {
                // Prefer a single batched OAuth call for ALL joined guilds (at most once per 60s)
                // instead of bursting /guilds/{id}/widget.json per guild, which triggers Cloudflare
                // 429 (Error 1015) on servers with Server Widget disabled.
                let should_fetch = {
                    let mut guard = last_me_fetch.lock().unwrap();
                    let ready = guard
                        .map(|t| t.elapsed() >= Duration::from_secs(60))
                        .unwrap_or(true);
                    if ready {
                        *guard = Some(Instant::now());
                    }
                    ready
                };
                if should_fetch {
                    match http
                        .get("https://discord.com/api/v10/users/@me/guilds?with_counts=true")
                        .bearer_auth(&access_token)
                        .send()
                        .await
                    {
                        Ok(resp) if resp.status().is_success() => {
                            if let Ok(arr) = resp.json::<Vec<Value>>().await {
                                for g in &arr {
                                    let Some(id) = g.get("id").and_then(|v| v.as_str()) else {
                                        continue;
                                    };
                                    if let Some(cnt) = g
                                        .get("approximate_presence_count")
                                        .and_then(|v| v.as_u64())
                                    {
                                        let c = cnt as u32;
                                        if id == guild_id {
                                            active_users = c;
                                        }
                                        batch_online_updates.push((id.to_string(), c));
                                    }
                                }
                            }
                        }
                        Ok(resp) => {
                            eprintln!(
                                "[ballista-discord] /users/@me/guilds?with_counts=true returned HTTP {}",
                                resp.status()
                            );
                        }
                        Err(e) => {
                            eprintln!(
                                "[ballista-discord] /users/@me/guilds?with_counts=true error: {e}"
                            );
                        }
                    }
                }
            } else {
                // No OAuth token available: fall back to public Server Widget endpoint.
                let url = format!("https://discord.com/api/v10/guilds/{guild_id}/widget.json");
                if let Ok(resp) = http.get(&url).send().await {
                    if resp.status().is_success() {
                        if let Ok(val) = resp.json::<Value>().await {
                            let p_cnt = val
                                .get("presence_count")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0) as u32;
                            let m_cnt = val
                                .get("members")
                                .and_then(|v| v.as_array())
                                .map(|a| a.len() as u32)
                                .unwrap_or(0);
                            active_users = p_cnt.max(m_cnt);
                        }
                    }
                }
            }

            if active_users == 0 && voice_fallback > 0 {
                active_users = voice_fallback;
            }

            let persist = {
                let mut st = state.write().unwrap();
                let mut changed = false;
                for (gid, cnt) in batch_online_updates {
                    if cnt > 0 || !st.server_online.contains_key(&gid) {
                        if st.server_online.insert(gid, cnt) != Some(cnt) {
                            changed = true;
                        }
                    }
                }
                if active_users > 0 || !st.server_online.contains_key(&guild_id) {
                    if st.server_online.insert(guild_id, active_users) != Some(active_users) {
                        changed = true;
                    }
                }
                if changed {
                    Some(ServerStatsPersist {
                        unreads: st.server_unreads.clone(),
                        unread_channels: st.server_unread_channels.clone(),
                        online: st.server_online.clone(),
                    })
                } else {
                    None
                }
            };
            if let Some(persist) = persist {
                save_server_stats(&data_dir, &persist);
                let _ = notif_tx.send(DiscordNotification::ServerStatsChanged);
            }
        });
    }

    fn spawn_code_exchange(
        &self,
        code: String,
        manual: bool,
        internal_tx: mpsc::UnboundedSender<InternalIpcMsg>,
    ) {
        let cfg = self.config_snapshot();
        let http = self.http.clone();
        let cfg_arc = self.config.clone();
        let data_dir = self.data_dir.clone();
        tokio::spawn(async move {
            let params = [
                ("client_id", cfg.client_id.trim()),
                ("client_secret", cfg.client_secret.trim()),
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("redirect_uri", cfg.redirect_uri.trim()),
            ];
            match http.post(DISCORD_TOKEN_URL).form(&params).send().await {
                Ok(resp) if resp.status().is_success() => {
                    if let Ok(val) = resp.json::<Value>().await {
                        if let Some(tok) = val.get("access_token").and_then(|v| v.as_str()) {
                            let rtok = val
                                .get("refresh_token")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());
                            {
                                let mut c = cfg_arc.write().unwrap();
                                c.access_token = tok.to_string();
                                if let Some(rt) = rtok {
                                    c.refresh_token = rt;
                                }
                                save_config(&data_dir, &c);
                            }
                            let _ = internal_tx.send(InternalIpcMsg::AuthenticateWithToken {
                                access_token: tok.to_string(),
                                manual,
                            });
                            return;
                        }
                    }
                    let _ = internal_tx.send(InternalIpcMsg::AuthFailed {
                        title: "Token Exchange Failed".into(),
                        body: "Discord did not return an access token. Verify Client Secret and Redirect URI.".into(),
                        manual,
                    });
                }
                Ok(resp) => {
                    let status = resp.status();
                    let body_txt = resp.text().await.unwrap_or_default();
                    let _ = internal_tx.send(InternalIpcMsg::AuthFailed {
                        title: "Token Exchange Failed".into(),
                        body: format!("HTTP {status}: Check Client Secret & Redirect URI ({body_txt})"),
                        manual,
                    });
                }
                Err(e) => {
                    let _ = internal_tx.send(InternalIpcMsg::AuthFailed {
                        title: "Token Exchange Failed".into(),
                        body: format!("Network error contacting Discord OAuth2: {e}"),
                        manual,
                    });
                }
            }
        });
    }

    fn spawn_refresh_token(&self, internal_tx: mpsc::UnboundedSender<InternalIpcMsg>) {
        let cfg = self.config_snapshot();
        let http = self.http.clone();
        let cfg_arc = self.config.clone();
        let data_dir = self.data_dir.clone();
        tokio::spawn(async move {
            let params = [
                ("client_id", cfg.client_id.trim()),
                ("client_secret", cfg.client_secret.trim()),
                ("grant_type", "refresh_token"),
                ("refresh_token", cfg.refresh_token.trim()),
            ];
            match http.post(DISCORD_TOKEN_URL).form(&params).send().await {
                Ok(resp) if resp.status().is_success() => {
                    if let Ok(val) = resp.json::<Value>().await {
                        if let Some(tok) = val.get("access_token").and_then(|v| v.as_str()) {
                            let rtok = val
                                .get("refresh_token")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());
                            {
                                let mut c = cfg_arc.write().unwrap();
                                c.access_token = tok.to_string();
                                if let Some(rt) = rtok {
                                    c.refresh_token = rt;
                                }
                                save_config(&data_dir, &c);
                            }
                            let _ = internal_tx.send(InternalIpcMsg::AuthenticateWithToken {
                                access_token: tok.to_string(),
                                manual: false,
                            });
                            return;
                        }
                    }
                }
                _ => {}
            }
            // Refresh failed — clear invalid refresh token and fall back to AUTHORIZE
            {
                let mut c = cfg_arc.write().unwrap();
                c.refresh_token.clear();
                save_config(&data_dir, &c);
            }
            let _ = internal_tx.send(InternalIpcMsg::RunAuthorize { manual: false });
        });
    }
}

enum InternalIpcMsg {
    AuthenticateWithToken { access_token: String, manual: bool },
    RunAuthorize { manual: bool },
    AuthFailed { title: String, body: String, manual: bool },
}

async fn send_frame(
    transport: &mut IpcTransport,
    pending: &mut HashMap<String, PendingKind>,
    cmd: &str,
    args: Option<Value>,
    evt: Option<&str>,
    kind: PendingKind,
) -> Result<(), String> {
    let nonce = Uuid::new_v4().to_string();
    let mut obj = serde_json::Map::new();
    obj.insert("cmd".into(), json!(cmd));
    obj.insert("nonce".into(), json!(nonce));
    if let Some(a) = args {
        obj.insert("args".into(), a);
    }
    if let Some(e) = evt {
        obj.insert("evt".into(), json!(e));
    }
    if !matches!(kind, PendingKind::Ignore) {
        pending.insert(nonce, kind);
    }
    transport.send_packet(1, &Value::Object(obj)).await
}

fn parse_user(u: &Value) -> DiscordUser {
    DiscordUser {
        id: u
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        username: u
            .get("username")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        global_name: u
            .get("global_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        avatar: u
            .get("avatar")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string()),
    }
}

fn extract_soundboard_sounds(data: &Value) -> Vec<SoundboardSound> {
    let arr_opt = if let Some(a) = data.as_array() {
        Some(a)
    } else if let Some(obj) = data.as_object() {
        obj.get("sounds")
            .or_else(|| obj.get("soundboard_sounds"))
            .or_else(|| obj.get("items"))
            .and_then(|v| v.as_array())
    } else {
        None
    };

    let mut sounds = Vec::new();
    if let Some(arr) = arr_opt {
        for item in arr {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let sid = obj
                .get("sound_id")
                .or_else(|| obj.get("id"))
                .and_then(|v| v.as_str().map(|s| s.to_string()).or_else(|| v.as_u64().map(|n| n.to_string())));
            let Some(sound_id) = sid.filter(|s| !s.is_empty()) else {
                continue;
            };
            let name = obj
                .get("name")
                .or_else(|| obj.get("sound"))
                .and_then(|v| v.as_str())
                .unwrap_or("Unnamed Sound")
                .to_string();
            let source_guild_id = obj
                .get("guild_id")
                .and_then(|v| v.as_str().map(|s| s.to_string()).or_else(|| v.as_u64().map(|n| n.to_string())))
                .filter(|s| !s.is_empty() && s != "0");
            let emoji_id = obj
                .get("emoji_id")
                .and_then(|v| v.as_str().map(|s| s.to_string()).or_else(|| v.as_u64().map(|n| n.to_string())))
                .filter(|s| !s.is_empty() && s != "0");
            let emoji_name = obj
                .get("emoji_name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            sounds.push(SoundboardSound {
                sound_id,
                name,
                source_guild_id,
                emoji_id,
                emoji_name,
            });
        }
    }
    sounds.sort_by_key(|s| s.name.to_lowercase());
    sounds
}

/// Rewrites `.webp` / `.gif` Discord CDN image URLs to `.png` (preserving query parameters)
/// so both static and animated (`a_...`) server icons, avatars, and emojis always return a
/// clean static PNG frame that decodes reliably on every platform.
pub fn normalize_discord_cdn_image_url(url: &str) -> String {
    let trimmed = url.trim();
    if !trimmed.contains("cdn.discordapp.com/") && !trimmed.contains("media.discordapp.net/") {
        return trimmed.to_string();
    }
    let (base, query) = match trimmed.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (trimmed, None),
    };
    let rewritten = if let Some(stem) = base.strip_suffix(".webp") {
        format!("{stem}.png")
    } else if let Some(stem) = base.strip_suffix(".gif") {
        format!("{stem}.png")
    } else {
        base.to_string()
    };
    match query {
        Some(q) => format!("{rewritten}?{q}"),
        None => rewritten,
    }
}

pub fn unicode_emoji_to_twemoji_url(emoji_text: &str) -> Option<String> {
    if emoji_text.is_empty() {
        return None;
    }
    let codepoints: Vec<String> = emoji_text
        .chars()
        .filter(|&c| c != '\u{fe0f}')
        .map(|ch| format!("{:x}", ch as u32))
        .collect();
    if codepoints.is_empty() {
        return None;
    }
    Some(format!(
        "https://cdn.jsdelivr.net/gh/twitter/twemoji@14.0.2/assets/72x72/{}.png",
        codepoints.join("-")
    ))
}

// --- Local IPC Socket Discovery & Transport (Native UnixStream + Flatpak Host Bridge) ---

pub fn find_ipc_socket_path() -> Option<PathBuf> {
    if let Ok(env_path) = std::env::var("DISCORD_IPC_PATH") {
        let p = PathBuf::from(&env_path);
        if p.exists() {
            return Some(p);
        }
    }

    let uid = current_uid();
    let runtime_dir =
        std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| format!("/run/user/{uid}"));
    let uid_dir = format!("/run/user/{uid}");

    let raw_dirs = vec![
        PathBuf::from(&runtime_dir),
        PathBuf::from(&uid_dir),
        PathBuf::from("/tmp"),
        PathBuf::from(&runtime_dir).join("snap.discord"),
        PathBuf::from(&runtime_dir).join("snap.discord-canary"),
        PathBuf::from(&runtime_dir).join("snap.discord-ptb"),
        PathBuf::from(&uid_dir).join("snap.discord"),
        PathBuf::from(&uid_dir).join("snap.discord-canary"),
        PathBuf::from(&uid_dir).join("snap.discord-ptb"),
        PathBuf::from(&runtime_dir).join("app/com.discordapp.Discord"),
        PathBuf::from(&runtime_dir).join("app/com.discordapp.DiscordCanary"),
        PathBuf::from(&runtime_dir).join("app/com.discordapp.DiscordPTB"),
        PathBuf::from(&uid_dir).join("app/com.discordapp.Discord"),
        PathBuf::from(&uid_dir).join("app/com.discordapp.DiscordCanary"),
        PathBuf::from(&uid_dir).join("app/com.discordapp.DiscordPTB"),
    ];

    let mut unique_dirs = Vec::new();
    for d in raw_dirs {
        if !unique_dirs.contains(&d) {
            unique_dirs.push(d);
        }
    }

    for i in 0..10 {
        for base in &unique_dirs {
            let candidate = base.join(format!("discord-ipc-{i}"));
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

fn current_uid() -> u32 {
    if let Ok(status) = fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                if let Some(first) = rest.split_whitespace().next() {
                    if let Ok(uid) = first.parse::<u32>() {
                        return uid;
                    }
                }
            }
        }
    }
    1000
}

enum IpcTransport {
    Unix(UnixStream),
    FlatpakBridge {
        _child: tokio::process::Child,
        stdin: tokio::process::ChildStdin,
        stdout: tokio::process::ChildStdout,
    },
}

impl IpcTransport {
    async fn send_packet(&mut self, op: u32, payload: &Value) -> Result<(), String> {
        let body = serde_json::to_vec(payload).map_err(|e| format!("JSON encode error: {e}"))?;
        let mut frame = Vec::with_capacity(8 + body.len());
        frame.extend_from_slice(&op.to_le_bytes());
        frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
        frame.extend_from_slice(&body);

        match self {
            IpcTransport::Unix(s) => write_all_and_flush(s, &frame).await,
            IpcTransport::FlatpakBridge { stdin, .. } => write_all_and_flush(stdin, &frame).await,
        }
    }

    async fn recv_packet(&mut self) -> Result<(u32, Value), String> {
        match self {
            IpcTransport::Unix(s) => read_frame(s).await,
            IpcTransport::FlatpakBridge { stdout, .. } => read_frame(stdout).await,
        }
    }
}

async fn write_all_and_flush<W: AsyncWrite + Unpin>(w: &mut W, data: &[u8]) -> Result<(), String> {
    w.write_all(data)
        .await
        .map_err(|e| format!("IPC write error: {e}"))?;
    w.flush()
        .await
        .map_err(|e| format!("IPC flush error: {e}"))
}

async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<(u32, Value), String> {
    let mut header = [0u8; 8];
    r.read_exact(&mut header)
        .await
        .map_err(|e| format!("IPC header read error: {e}"))?;
    let op = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if len > 16 * 1024 * 1024 {
        return Err(format!("IPC frame too large: {len} bytes"));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)
        .await
        .map_err(|e| format!("IPC body read error: {e}"))?;
    let val: Value =
        serde_json::from_slice(&body).map_err(|e| format!("IPC JSON decode error: {e}"))?;
    Ok((op, val))
}

async fn connect_ipc_transport() -> Result<IpcTransport, String> {
    if let Some(path) = find_ipc_socket_path() {
        if let Ok(stream) = UnixStream::connect(&path).await {
            return Ok(IpcTransport::Unix(stream));
        }
    }
    if Path::new("/.flatpak-info").exists() {
        return connect_flatpak_bridge().await;
    }
    Err("Discord IPC socket not found".into())
}

async fn connect_flatpak_bridge() -> Result<IpcTransport, String> {
    let bridge_py = r#"
import os, socket, sys, threading
env_path = os.environ.get('DISCORD_IPC_PATH')
path = env_path if env_path and os.path.exists(env_path) else None
if not path:
    uid = os.getuid()
    rd = os.environ.get('XDG_RUNTIME_DIR', f'/run/user/{uid}')
    dirs = [rd, f'/run/user/{uid}', '/tmp',
            f'{rd}/snap.discord', f'{rd}/snap.discord-canary', f'{rd}/snap.discord-ptb',
            f'{rd}/app/com.discordapp.Discord', f'{rd}/app/com.discordapp.DiscordCanary', f'{rd}/app/com.discordapp.DiscordPTB']
    for i in range(10):
        for d in dirs:
            p = os.path.join(d, f'discord-ipc-{i}')
            if os.path.exists(p):
                path = p; break
        if path: break
if not path: sys.exit(1)
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(path)
def pin():
    try:
        while True:
            d = os.read(0, 4096)
            if not d: break
            s.sendall(d)
    except: pass
threading.Thread(target=pin, daemon=True).start()
try:
    while True:
        d = s.recv(4096)
        if not d: break
        os.write(1, d)
except: pass
"#;
    let mut child = TokioCommand::new("flatpak-spawn")
        .args(["--host", "--directory=/", "python3", "-c", bridge_py])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Failed to spawn flatpak bridge: {e}"))?;

    tokio::time::sleep(Duration::from_millis(100)).await;
    if let Ok(Some(status)) = child.try_wait() {
        return Err(format!("Flatpak bridge exited early: {status}"));
    }

    let stdin = child.stdin.take().ok_or("Missing bridge stdin")?;
    let stdout = child.stdout.take().ok_or("Missing bridge stdout")?;
    Ok(IpcTransport::FlatpakBridge {
        _child: child,
        stdin,
        stdout,
    })
}

// --- Config & Persisted State Helpers ---

pub fn load_config(data_dir: &Path) -> DiscordConfig {
    let cfg_path = data_dir.join("config.json");
    if let Ok(raw) = fs::read_to_string(&cfg_path) {
        if let Ok(cfg) = serde_json::from_str::<DiscordConfig>(&raw) {
            return cfg;
        }
    }

    // One-time read-only import of Discord credentials from legacy DiscordSC settings if present
    if let Some(imported) = try_import_legacy_discordsc_config() {
        save_config(data_dir, &imported);
        return imported;
    }

    DiscordConfig::default()
}

fn try_import_legacy_discordsc_config() -> Option<DiscordConfig> {
    let home = std::env::var("HOME").ok()?;
    let xdg_data = std::env::var("XDG_DATA_HOME")
        .unwrap_or_else(|_| format!("{home}/.local/share"));
    let candidates = [
        PathBuf::from(&xdg_data)
            .join("ballista/settings/plugins/com_oparada_DiscordSC/settings.json"),
        PathBuf::from(&home).join(
            ".var/app/com.core447.StreamController/data/settings/plugins/com_oparada_DiscordSC/settings.json",
        ),
    ];

    for path in candidates {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let obj = val
            .get("settings")
            .and_then(|v| v.as_object())
            .or_else(|| val.as_object())?;
        let client_id = obj
            .get("client_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if client_id.is_empty() {
            continue;
        }
        let client_secret = obj
            .get("client_secret")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let redirect_uri = obj
            .get("redirect_uri")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("http://localhost:9000")
            .trim()
            .to_string();
        let access_token = obj
            .get("access_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let refresh_token = obj
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        return Some(DiscordConfig {
            client_id,
            client_secret,
            redirect_uri,
            access_token,
            refresh_token,
            ..Default::default()
        });
    }
    None
}

pub fn save_config(data_dir: &Path, cfg: &DiscordConfig) {
    let _ = fs::create_dir_all(data_dir);
    let path = data_dir.join("config.json");
    let tmp = data_dir.join("config.json.tmp");
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

pub fn load_unread_notifications(data_dir: &Path) -> Vec<UnreadNotification> {
    let path = data_dir.join("unread_state.json");
    fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn save_unread_notifications(data_dir: &Path, list: &[UnreadNotification]) {
    let _ = fs::create_dir_all(data_dir);
    let path = data_dir.join("unread_state.json");
    let tmp = data_dir.join("unread_state.json.tmp");
    if let Ok(json) = serde_json::to_string_pretty(list) {
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

pub fn load_server_stats(data_dir: &Path) -> ServerStatsPersist {
    let path = data_dir.join("server_stats.json");
    fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn save_server_stats(data_dir: &Path, stats: &ServerStatsPersist) {
    let _ = fs::create_dir_all(data_dir);
    let path = data_dir.join("server_stats.json");
    let tmp = data_dir.join("server_stats.json.tmp");
    if let Ok(json) = serde_json::to_string_pretty(stats) {
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}
