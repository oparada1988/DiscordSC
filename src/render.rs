use crate::discord_ipc::{CallParticipant, ChannelInfo, DiscordState};
use crate::draw::{
    blit_pixmap, blit_pixmap_circular, blit_pixmap_scaled_centered, draw_text, fill_circle,
    fill_rounded_rect, load_image_fitted, load_image_scaled, measure_text_width, rgba8_to_pixmap,
    stroke_arc, stroke_circle, stroke_line, stroke_rounded_rect, TextAlign,
};
use crate::icons::{draw_symbolic_icon, SymIcon};
use image::codecs::gif::GifDecoder;
use image::imageops::FilterType;
use image::{AnimationDecoder, DynamicImage};
use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tiny_skia::Pixmap;

pub const DISCORD_BLURPLE: [u8; 4] = [88, 101, 242, 255];
pub const DISCORD_GREEN: [u8; 4] = [35, 165, 89, 255];
pub const DISCORD_RED: [u8; 4] = [242, 63, 67, 255];

/// Identifies each of the 10 bespoke 30 FPS animated GIF action assets bundled in `assets/animations/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnimClip {
    Mute,
    Deafen,
    PushToTalk,
    InputMode,
    VoiceChannel,
    Soundboard,
    TextChannel,
    Notification,
    ServerStatus,
    CallMixer,
}

impl AnimClip {
    pub fn filename(self) -> &'static str {
        match self {
            Self::Mute => "mute_animated_sample.gif",
            Self::Deafen => "deafen_animated_sample.gif",
            Self::PushToTalk => "push_to_talk_animated_sample.gif",
            Self::InputMode => "input_mode_animated_sample.gif",
            Self::VoiceChannel => "voice_channel_animated_sample.gif",
            Self::Soundboard => "soundboard_animated_sample.gif",
            Self::TextChannel => "text_channel_animated_sample.gif",
            Self::Notification => "notification_animated_sample.gif",
            Self::ServerStatus => "server_status_animated_sample.gif",
            Self::CallMixer => "call_mixer_animated_sample.gif",
        }
    }

    /// Exact inclusive `(start, end)` frame ranges used by resting states and one-shot clips.
    /// Decoding & caching ONLY these frames skips ~68% of static padding frames, cutting RAM and
    /// first-load decode CPU by ~68%.
    pub fn needed_spans(self) -> &'static [(usize, usize)] {
        match self {
            Self::Mute => &[(0, 0), (26, 37), (40, 40), (69, 81)],
            Self::Deafen => &[(0, 0), (26, 37), (40, 40), (69, 81)],
            Self::PushToTalk => &[(0, 0), (22, 33), (68, 80)],
            Self::InputMode => &[(0, 0), (26, 40), (42, 42), (68, 82)],
            Self::VoiceChannel => &[(0, 0), (24, 42), (68, 80)],
            Self::Soundboard => &[(0, 0), (18, 44)],
            Self::TextChannel => &[(0, 0), (19, 30), (71, 79)],
            Self::Notification => &[(0, 0), (16, 46), (68, 83)],
            Self::ServerStatus => &[(0, 0), (17, 38), (75, 84)],
            Self::CallMixer => &[(0, 0), (17, 46)],
        }
    }

    pub fn uses_frame(self, idx: usize) -> bool {
        self.needed_spans().iter().any(|&(s, e)| idx >= s && idx <= e)
    }

    pub fn max_needed_frame(self) -> usize {
        self.needed_spans().iter().map(|&(_, e)| e).max().unwrap_or(0)
    }

    #[cfg(test)]
    pub const ALL: [Self; 10] = [
        Self::Mute,
        Self::Deafen,
        Self::PushToTalk,
        Self::InputMode,
        Self::VoiceChannel,
        Self::Soundboard,
        Self::TextChannel,
        Self::Notification,
        Self::ServerStatus,
        Self::CallMixer,
    ];
}

/// Strictly non-looping one-shot GIF clip player.
/// Plays ONLY the exact trimmed motion frame sequence once at 30 FPS and terminates to 0 FPS idle.
#[derive(Debug, Clone)]
pub struct ClipPlayback {
    pub clip: AnimClip,
    pub frames: Vec<usize>,
    pub cursor: usize,
    pub accum_secs: f32,
}

impl ClipPlayback {
    pub fn from_range(clip: AnimClip, start: usize, end_inclusive: usize) -> Self {
        let frames: Vec<usize> = if start <= end_inclusive {
            (start..=end_inclusive).collect()
        } else {
            (end_inclusive..=start).rev().collect()
        };
        Self {
            clip,
            frames,
            cursor: 0,
            accum_secs: 0.0,
        }
    }

    pub fn from_spans(clip: AnimClip, spans: &[(usize, usize)]) -> Self {
        let mut frames = Vec::new();
        for &(s, e) in spans {
            if s <= e {
                frames.extend(s..=e);
            } else {
                frames.extend((e..=s).rev());
            }
        }
        Self {
            clip,
            frames,
            cursor: 0,
            accum_secs: 0.0,
        }
    }

    // Exact visually-verified transition slices (zero static padding, never looping!)
    pub fn mute_on() -> Self {
        Self::from_range(AnimClip::Mute, 26, 37)
    }
    pub fn mute_off() -> Self {
        Self::from_range(AnimClip::Mute, 69, 81)
    }
    pub fn deafen_on() -> Self {
        Self::from_range(AnimClip::Deafen, 26, 37)
    }
    pub fn deafen_off() -> Self {
        Self::from_range(AnimClip::Deafen, 69, 81)
    }
    pub fn ptt_down() -> Self {
        Self::from_range(AnimClip::PushToTalk, 22, 33)
    }
    pub fn ptt_up() -> Self {
        Self::from_range(AnimClip::PushToTalk, 68, 80)
    }
    pub fn input_to_ptt() -> Self {
        Self::from_range(AnimClip::InputMode, 26, 40)
    }
    pub fn input_to_va() -> Self {
        Self::from_range(AnimClip::InputMode, 68, 82)
    }
    pub fn voice_join() -> Self {
        Self::from_range(AnimClip::VoiceChannel, 24, 42)
    }
    pub fn voice_leave() -> Self {
        Self::from_range(AnimClip::VoiceChannel, 68, 80)
    }
    pub fn soundboard_blast() -> Self {
        Self::from_range(AnimClip::Soundboard, 18, 44)
    }
    pub fn text_channel_ping() -> Self {
        Self::from_spans(AnimClip::TextChannel, &[(19, 30), (71, 79)])
    }
    pub fn notification_ring() -> Self {
        Self::from_range(AnimClip::Notification, 16, 46)
    }
    pub fn notification_clear() -> Self {
        Self::from_range(AnimClip::Notification, 68, 83)
    }
    pub fn server_status_pulse() -> Self {
        Self::from_spans(AnimClip::ServerStatus, &[(17, 38), (75, 84)])
    }
    pub fn call_mixer_pulse() -> Self {
        Self::from_range(AnimClip::CallMixer, 17, 46)
    }

    pub fn current_frame_idx(&self) -> usize {
        self.frames
            .get(self.cursor)
            .copied()
            .or_else(|| self.frames.last().copied())
            .unwrap_or(0)
    }

    /// Advances playback by `dt` seconds at 30 FPS.
    /// Returns `true` while still playing, `false` once finished (strictly one-shot, NEVER loops!).
    pub fn step(&mut self, dt: f32) -> bool {
        if self.frames.is_empty() {
            return false;
        }
        const FRAME_DT: f32 = 1.0 / 30.0;
        self.accum_secs += dt.max(0.0);
        let advance = (self.accum_secs / FRAME_DT).floor() as usize;
        if advance > 0 {
            self.accum_secs -= advance as f32 * FRAME_DT;
            self.cursor += advance;
        }
        self.cursor < self.frames.len()
    }
}

/// Lightweight fallback one-shot effect (used for Stream Deck + dials and custom server/emoji icons).
/// Strictly decays to 0.0 (~260–345ms) and NEVER loops while idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimKind {
    SoundRipple,
    Flash,
}

#[derive(Debug, Clone, Copy)]
pub struct OneShotEffect {
    pub kind: AnimKind,
    pub remaining: f32,
    pub accent: [u8; 4],
}

impl OneShotEffect {
    pub fn new(kind: AnimKind, accent: [u8; 4]) -> Self {
        Self {
            kind,
            remaining: 1.0,
            accent,
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let speed = match self.kind {
            AnimKind::SoundRipple => 2.9, // ~345ms
            AnimKind::Flash => 3.8,       // ~260ms
        };
        self.remaining = (self.remaining - dt * speed).max(0.0);
        self.remaining > 0.001
    }
}

/// Caches decoded native PNG assets and lazily-decoded sparse 144×144 GIF animation frames
/// (ONLY active + resting indices, skipping ~68% static padding) plus their pre-encoded
/// Base64 PNG payloads so 20 FPS one-shot playback incurs near-zero CPU after first load.
pub struct AssetBank {
    assets_dir: PathBuf,
    scaled_cache: Mutex<HashMap<(String, u32, u32), Arc<Pixmap>>>,
    raw_cache: Mutex<HashMap<String, Arc<Pixmap>>>,
    gif_cache: Mutex<HashMap<AnimClip, Arc<HashMap<usize, Arc<Pixmap>>>>>,
    gif_b64_cache: Mutex<HashMap<(AnimClip, usize), Arc<String>>>,
}

impl AssetBank {
    pub fn new(plugin_dir: Option<&Path>) -> Self {
        let assets_dir = resolve_assets_dir(plugin_dir);
        Self {
            assets_dir,
            scaled_cache: Mutex::new(HashMap::new()),
            raw_cache: Mutex::new(HashMap::new()),
            gif_cache: Mutex::new(HashMap::new()),
            gif_b64_cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn set_plugin_dir(&mut self, plugin_dir: &Path) {
        let candidate = plugin_dir.join("assets");
        if candidate.is_dir() {
            self.assets_dir = candidate;
            self.scaled_cache.lock().unwrap().clear();
            self.raw_cache.lock().unwrap().clear();
            self.gif_cache.lock().unwrap().clear();
            self.gif_b64_cache.lock().unwrap().clear();
        }
    }

    pub fn asset_path(&self, filename: &str) -> PathBuf {
        self.assets_dir.join(filename)
    }

    pub fn load_named_scaled(&self, filename: &str, w: u32, h: u32) -> Option<Arc<Pixmap>> {
        let key = (filename.to_string(), w, h);
        if let Some(cached) = self.scaled_cache.lock().unwrap().get(&key) {
            return Some(cached.clone());
        }
        let path = self.assets_dir.join(filename);
        let pm = Arc::new(load_image_scaled(&path, w, h)?);
        self.scaled_cache.lock().unwrap().insert(key, pm.clone());
        Some(pm)
    }

    pub fn load_named_fitted(&self, filename: &str, max_w: u32, max_h: u32) -> Option<Arc<Pixmap>> {
        let key = format!("fit:{filename}:{max_w}x{max_h}");
        if let Some(cached) = self.raw_cache.lock().unwrap().get(&key) {
            return Some(cached.clone());
        }
        let path = self.assets_dir.join(filename);
        let pm = Arc::new(load_image_fitted(&path, max_w, max_h)?);
        self.raw_cache.lock().unwrap().insert(key, pm.clone());
        Some(pm)
    }

    /// Lazily decodes ONLY the active + resting frames of a bundled animated GIF into cached
    /// 144×144 premultiplied Pixmaps, stopping immediately once `max_needed_frame()` is reached.
    pub fn load_gif_frames(&self, clip: AnimClip) -> Option<Arc<HashMap<usize, Arc<Pixmap>>>> {
        if let Some(cached) = self.gif_cache.lock().unwrap().get(&clip) {
            return Some(cached.clone());
        }
        let path = self.assets_dir.join("animations").join(clip.filename());
        let file = File::open(&path).ok()?;
        let decoder = GifDecoder::new(BufReader::new(file)).ok()?;
        let max_idx = clip.max_needed_frame();
        let mut pixmaps: HashMap<usize, Arc<Pixmap>> = HashMap::new();
        for (idx, frame_res) in decoder.into_frames().enumerate() {
            if idx > max_idx {
                break;
            }
            let Ok(frame) = frame_res else {
                break;
            };
            if !clip.uses_frame(idx) {
                continue;
            }
            let rgba_buf = frame.into_buffer();
            let resized = DynamicImage::ImageRgba8(rgba_buf)
                .resize_exact(144, 144, FilterType::Triangle)
                .to_rgba8();
            if let Some(pm) = rgba8_to_pixmap(&resized, 144, 144) {
                pixmaps.insert(idx, Arc::new(pm));
            }
        }
        if pixmaps.is_empty() {
            return None;
        }
        let arc = Arc::new(pixmaps);
        self.gif_cache.lock().unwrap().insert(clip, arc.clone());
        Some(arc)
    }

    /// Returns a specific cached 144×144 frame from a bundled animated GIF.
    pub fn gif_frame(&self, clip: AnimClip, frame_idx: usize) -> Option<Arc<Pixmap>> {
        let frames = self.load_gif_frames(clip)?;
        frames
            .get(&frame_idx)
            .or_else(|| frames.get(&0))
            .cloned()
    }

    /// Returns the cached Base64-encoded PNG for a pure animated GIF frame, avoiding repeated
    /// PNG compression and Base64 encoding across subsequent presses.
    pub fn gif_frame_png_b64(&self, clip: AnimClip, frame_idx: usize) -> Option<Arc<String>> {
        let key = (clip, frame_idx);
        if let Some(cached) = self.gif_b64_cache.lock().unwrap().get(&key) {
            return Some(cached.clone());
        }
        let pm = self.gif_frame(clip, frame_idx)?;
        let png = crate::protocol::pixmap_to_png(&pm)?;
        let b64 = Arc::new(crate::protocol::encode_base64(&png));
        self.gif_b64_cache.lock().unwrap().insert(key, b64.clone());
        Some(b64)
    }
}

pub fn resolve_assets_dir(plugin_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = plugin_dir {
        let p = dir.join("assets");
        if p.is_dir() {
            return p;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.parent().and_then(|d| d.parent()).and_then(|d| d.parent()) {
            let a = p.join("assets");
            if a.is_dir() {
                return a;
            }
        }
    }
    let manifest_assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets");
    if manifest_assets.is_dir() {
        return manifest_assets;
    }
    PathBuf::from("assets")
}

/// Applies optional lightweight fallback one-shot effect and/or active hold progress ring onto a 144×144 key.
pub fn apply_key_oneshot_effect(
    base: &Pixmap,
    effect: Option<OneShotEffect>,
    hold_progress: f32,
) -> Pixmap {
    let mut pm = Pixmap::new(144, 144).unwrap();

    if let Some(eff) = effect.filter(|e| e.remaining > 0.001) {
        let p = (1.0 - eff.remaining).clamp(0.0, 1.0);
        let fade = eff.remaining.powf(1.35);

        match eff.kind {
            AnimKind::SoundRipple => {
                let scale = 1.0 + 0.05 * (p * std::f32::consts::PI).sin();
                blit_pixmap_scaled_centered(&mut pm, base, scale);

                let r1 = 22.0 + p * 48.0;
                let a1 = (225.0 * fade).round().clamp(0.0, 255.0) as u8;
                stroke_circle(&mut pm, 72.0, 72.0, r1, [255, 255, 255, a1], 3.4);

                let p2 = (p - 0.16).max(0.0) / 0.84;
                if p2 > 0.01 {
                    let r2 = 16.0 + p2 * 44.0;
                    let a2 = (185.0 * (1.0 - p2).powf(1.2)).round().clamp(0.0, 255.0) as u8;
                    stroke_circle(
                        &mut pm,
                        72.0,
                        72.0,
                        r2,
                        [eff.accent[0], eff.accent[1], eff.accent[2], a2],
                        2.6,
                    );
                }
            }
            AnimKind::Flash => {
                let scale = 1.0 + 0.04 * (p * std::f32::consts::PI).sin();
                blit_pixmap_scaled_centered(&mut pm, base, scale);

                let border_a = (210.0 * fade).round().clamp(0.0, 255.0) as u8;
                stroke_rounded_rect(
                    &mut pm,
                    4.0,
                    4.0,
                    136.0,
                    136.0,
                    16.0,
                    [eff.accent[0], eff.accent[1], eff.accent[2], border_a],
                    4.0,
                );
                let wash_a = (46.0 * fade).round().clamp(0.0, 255.0) as u8;
                fill_rounded_rect(&mut pm, 0.0, 0.0, 144.0, 144.0, 0.0, [255, 255, 255, wash_a]);
            }
        }
    } else {
        blit_pixmap(&mut pm, base, 0, 0);
    }

    if hold_progress > 0.01 {
        let sweep = hold_progress.clamp(0.0, 1.0) * 360.0;
        stroke_circle(&mut pm, 72.0, 72.0, 62.0, [0, 0, 0, 115], 7.0);
        stroke_arc(&mut pm, 72.0, 72.0, 62.0, -90.0, sweep, DISCORD_RED, 5.0);
    }

    pm
}

/// Renders a 144×144 key: plays the active one-shot GIF clip frame if playing, otherwise displays
/// either the exact resting GIF frame (for pixel-seamless transitions like Mute/Deafen slash) or native PNG.
pub fn render_animated_or_static_key(
    bank: &AssetBank,
    fallback_png: &str,
    resting_gif_frame: Option<(AnimClip, usize)>,
    custom_image: Option<&Path>,
    active_clip: Option<&ClipPlayback>,
    effect: Option<OneShotEffect>,
    hold_progress: f32,
) -> Pixmap {
    // If a custom server icon is active, keep it visible with subtle flash instead of replacing it with generic GIF
    if let Some(custom_path) = custom_image {
        if let Some(base) = load_image_scaled(custom_path, 144, 144) {
            return apply_key_oneshot_effect(&base, effect, hold_progress);
        }
    }

    if let Some(cp) = active_clip {
        if let Some(frame_pm) = bank.gif_frame(cp.clip, cp.current_frame_idx()) {
            return apply_key_oneshot_effect(&frame_pm, None, hold_progress);
        }
    }

    let base = resting_gif_frame
        .and_then(|(clip, idx)| bank.gif_frame(clip, idx).map(|a| (*a).clone()))
        .or_else(|| bank.load_named_scaled(fallback_png, 144, 144).map(|a| (*a).clone()))
        .unwrap_or_else(|| {
            let mut fallback = Pixmap::new(144, 144).unwrap();
            fill_rounded_rect(&mut fallback, 0.0, 0.0, 144.0, 144.0, 0.0, DISCORD_BLURPLE);
            fallback
        });

    apply_key_oneshot_effect(&base, effect, hold_progress)
}

/// Renders Soundboard key: uses custom Discord emoji / Twemoji (with one-shot ripple on play)
/// or plays the native animated airhorn blast GIF once when triggered!
pub fn render_soundboard_key(
    bank: &AssetBank,
    connected: bool,
    emoji_icon_path: Option<&Path>,
    active_clip: Option<&ClipPlayback>,
    effect: Option<OneShotEffect>,
) -> Pixmap {
    if !connected {
        return render_animated_or_static_key(
            bank,
            "soundboard_disconnected.png",
            None,
            None,
            None,
            effect,
            0.0,
        );
    }
    if let Some(ep) = emoji_icon_path {
        if let Some(emoji_pm) = load_image_fitted(ep, 96, 96) {
            let mut pm = Pixmap::new(144, 144).unwrap();
            fill_rounded_rect(&mut pm, 0.0, 0.0, 144.0, 144.0, 0.0, [30, 32, 42, 255]);
            let dx = ((144 - emoji_pm.width()) / 2) as i32;
            let dy = ((132 - emoji_pm.height()) / 2) as i32;
            blit_pixmap(&mut pm, &emoji_pm, dx, dy);
            return apply_key_oneshot_effect(&pm, effect, 0.0);
        }
    }
    render_animated_or_static_key(
        bank,
        "soundboard.png",
        Some((AnimClip::Soundboard, 0)),
        None,
        active_clip,
        effect,
        0.0,
    )
}

/// Renders Server Status key (144×144): server icon (or animated/static `server_status` GIF/PNG)
/// with top-right red unread pill and bottom native user-count badge composited cleanly on top.
#[allow(clippy::too_many_arguments)]
pub fn render_server_status_key(
    bank: &AssetBank,
    connected: bool,
    guild_configured: bool,
    server_icon_path: Option<&Path>,
    unread_count: u32,
    online_count: u32,
    active_clip: Option<&ClipPlayback>,
    effect: Option<OneShotEffect>,
) -> Pixmap {
    if !connected {
        return render_animated_or_static_key(
            bank,
            "server_status_disconnected.png",
            None,
            None,
            None,
            effect,
            0.0,
        );
    }
    if !guild_configured {
        return render_animated_or_static_key(
            bank,
            "server_status.png",
            Some((AnimClip::ServerStatus, 0)),
            None,
            active_clip,
            effect,
            0.0,
        );
    }

    let mut base = if let Some(icon_p) = server_icon_path {
        load_image_scaled(icon_p, 144, 144)
    } else if let Some(cp) = active_clip {
        bank.gif_frame(cp.clip, cp.current_frame_idx()).map(|a| (*a).clone())
    } else {
        bank.gif_frame(AnimClip::ServerStatus, 0).map(|a| (*a).clone())
    }
    .or_else(|| {
        bank.load_named_scaled("server_status.png", 144, 144)
            .map(|a| (*a).clone())
    })
    .unwrap_or_else(|| Pixmap::new(144, 144).unwrap());

    // 1. Top-Right Red Unread Pill
    if unread_count > 0 {
        let count_str = if unread_count < 999 {
            unread_count.to_string()
        } else {
            "999+".to_string()
        };
        let fsize: f32 = 24.0;
        let tw = measure_text_width(&count_str, fsize, true);
        let pill_h: f32 = 36.0;
        let pill_w = (pill_h * 1.15_f32).max(tw + 18.0).min(120.0);
        let pr_x2 = 144.0 - 7.0;
        let pr_x1 = pr_x2 - pill_w;
        let pr_y1 = 7.0;

        fill_rounded_rect(&mut base, pr_x1, pr_y1, pill_w, pill_h, pill_h * 0.5, [235, 35, 42, 255]);
        stroke_rounded_rect(&mut base, pr_x1, pr_y1, pill_w, pill_h, pill_h * 0.5, [255, 255, 255, 255], 2.2);
        draw_text(
            &mut base,
            &count_str,
            pr_x1 + pill_w * 0.5,
            pr_y1 + pill_h * 0.72,
            fsize,
            pill_w - 8.0,
            true,
            TextAlign::Center,
            [255, 255, 255, 255],
            false,
        );
    }

    // 2. Bottom User Count Badge
    let badge_file = if online_count >= 1000 {
        "user_count_over_1000.png"
    } else if online_count >= 100 {
        "user_count_over_100.png"
    } else {
        "user_count_badge.png"
    };
    let badge_h = 36u32;
    if let Some(badge) = bank.load_named_fitted(badge_file, 134, badge_h) {
        let bw = badge.width() as i32;
        let bh = badge.height() as i32;
        let bx = (144 - bw) / 2;
        let by = 144 - bh - 7;
        blit_pixmap(&mut base, &badge, bx, by);

        let user_str = online_count.to_string();
        let fsize = (bh as f32 * 0.58).clamp(13.0, 21.0);
        let right_x = (bx + bw) as f32 - (bh as f32 * 0.30);
        let baseline = by as f32 + (bh as f32 * 0.70);
        draw_text(
            &mut base,
            &user_str,
            right_x,
            baseline,
            fsize,
            (bw as f32 * 0.68).max(24.0),
            true,
            TextAlign::Right,
            [255, 255, 255, 255],
            true,
        );
    }

    let apply_eff = if server_icon_path.is_some() { effect } else { None };
    apply_key_oneshot_effect(&base, apply_eff, 0.0)
}

/// Renders Notification Hub key (144×144):
/// - Plays the ringing bell GIF once on new notification or dismiss sparkle GIF once on clear!
/// - When settled with unread notifications: shows circular sender avatar + red stadium unread capsule.
/// - While physically held (0.55s): overlays circular hold-to-clear progress ring.
#[allow(clippy::too_many_arguments)]
pub fn render_notification_key(
    bank: &AssetBank,
    connected: bool,
    total_unreads: u32,
    avatar_path: Option<&Path>,
    cleared_flash: bool,
    active_clip: Option<&ClipPlayback>,
    effect: Option<OneShotEffect>,
    hold_progress: f32,
) -> Pixmap {
    if !connected {
        return render_animated_or_static_key(
            bank,
            "notification_disconnected.png",
            None,
            None,
            None,
            effect,
            0.0,
        );
    }

    // Play the bespoke ringing-bell or dismiss-sparkle clip when triggered!
    if let Some(cp) = active_clip {
        if let Some(mut frame_pm) = bank.gif_frame(cp.clip, cp.current_frame_idx()).map(|a| (*a).clone()) {
            if cleared_flash && total_unreads == 0 {
                fill_rounded_rect(&mut frame_pm, 22.0, 108.0, 100.0, 26.0, 13.0, [20, 24, 32, 215]);
                draw_text(
                    &mut frame_pm,
                    "Cleared",
                    72.0,
                    126.0,
                    14.0,
                    92.0,
                    true,
                    TextAlign::Center,
                    [255, 255, 255, 255],
                    false,
                );
            }
            return apply_key_oneshot_effect(&frame_pm, None, hold_progress);
        }
    }

    let mut base = bank
        .load_named_scaled("notifications_base.png", 144, 144)
        .map(|a| (*a).clone())
        .unwrap_or_else(|| {
            let mut f = Pixmap::new(144, 144).unwrap();
            fill_rounded_rect(&mut f, 0.0, 0.0, 144.0, 144.0, 0.0, DISCORD_BLURPLE);
            f
        });

    if total_unreads > 0 {
        let av_d = 100.0;
        let av_cx = 72.0;
        let av_cy = 77.0;
        let av_pm = avatar_path
            .and_then(|p| load_image_scaled(p, 104, 104))
            .unwrap_or_else(|| {
                let mut f = Pixmap::new(104, 104).unwrap();
                fill_rounded_rect(&mut f, 0.0, 0.0, 104.0, 104.0, 0.0, DISCORD_BLURPLE);
                draw_symbolic_icon(&mut f, SymIcon::Discord, 52.0, 52.0, 54, [255, 255, 255, 240]);
                f
            });
        fill_circle(&mut base, av_cx, av_cy, av_d * 0.5 + 2.0, [24, 26, 36, 160]);
        blit_pixmap_circular(&mut base, &av_pm, av_cx, av_cy, av_d);

        // Top-Center Red Stadium Unread Capsule
        let count_str = if total_unreads < 100 {
            total_unreads.to_string()
        } else {
            "99+".to_string()
        };
        let fsize = match count_str.len() {
            1 => 20.0,
            2 => 18.5,
            _ => 16.0,
        };
        let tw = measure_text_width(&count_str, fsize, true);
        let badge_h: f32 = 30.0;
        let h_pad: f32 = if count_str.len() > 1 { 10.0 } else { 0.0 };
        let badge_w = badge_h.max(tw + h_pad * 2.0).min(88.0);
        let bx0 = 72.0 - badge_w * 0.5;
        let by0 = 25.0 - badge_h * 0.5;

        fill_rounded_rect(&mut base, bx0, by0, badge_w, badge_h, badge_h * 0.5, [238, 32, 42, 255]);
        stroke_rounded_rect(&mut base, bx0, by0, badge_w, badge_h, badge_h * 0.5, [255, 255, 255, 255], 2.4);
        draw_text(
            &mut base,
            &count_str,
            72.0,
            by0 + badge_h * 0.72,
            fsize,
            badge_w - 6.0,
            true,
            TextAlign::Center,
            [255, 255, 255, 255],
            false,
        );
    } else if cleared_flash {
        fill_rounded_rect(&mut base, 22.0, 108.0, 100.0, 26.0, 13.0, [20, 24, 32, 215]);
        draw_text(
            &mut base,
            "Cleared",
            72.0,
            126.0,
            14.0,
            92.0,
            true,
            TextAlign::Center,
            [255, 255, 255, 255],
            false,
        );
    }

    apply_key_oneshot_effect(&base, effect, hold_progress)
}

// --- Stream Deck + 200x100 Transparent Dial Strip Renderers & Call Mixer Key ---

fn draw_dial_glass_card(pm: &mut Pixmap, border_col: [u8; 4], flash: Option<OneShotEffect>) {
    fill_rounded_rect(pm, 4.0, 4.0, 192.0, 92.0, 14.0, [18, 20, 27, 204]);
    stroke_rounded_rect(pm, 4.0, 4.0, 192.0, 92.0, 14.0, border_col, 1.5);

    if let Some(eff) = flash.filter(|e| e.remaining > 0.001) {
        let a = (170.0 * eff.remaining).round().clamp(0.0, 255.0) as u8;
        stroke_rounded_rect(
            pm,
            4.0,
            4.0,
            192.0,
            92.0,
            14.0,
            [eff.accent[0], eff.accent[1], eff.accent[2], a],
            2.4,
        );
    }
}

/// Renders Stream Deck + 200×100 transparent Call Mixer Touch Strip card.
#[allow(clippy::too_many_arguments)]
pub fn render_call_mixer_dial(
    bank: &AssetBank,
    connected: bool,
    in_matching_call: bool,
    configured_server_name: &str,
    server_icon_path: Option<&Path>,
    participant: Option<&CallParticipant>,
    avatar_path: Option<&Path>,
    is_speaking: bool,
    display_vol: f32,
    selected_idx: usize,
    total_count: usize,
    effect: Option<OneShotEffect>,
    hold_progress: f32,
) -> Pixmap {
    let mut pm = Pixmap::new(200, 100).unwrap();

    let (header, status_str, status_col, ring_col, ring_w, vol_opt, count_str, is_muted) =
        if !connected {
            (
                if configured_server_name.is_empty() {
                    "Discord"
                } else {
                    configured_server_name
                },
                "OFFLINE",
                [235, 100, 100, 255],
                [78, 82, 92, 255],
                2.2,
                None,
                "-/-".to_string(),
                false,
            )
        } else if !in_matching_call {
            (
                if configured_server_name.is_empty() {
                    "Call Mixer"
                } else {
                    configured_server_name
                },
                "NO CALL",
                [148, 155, 164, 255],
                [88, 101, 242, 180],
                2.2,
                None,
                "-/-".to_string(),
                false,
            )
        } else if let Some(p) = participant {
            let (st, sc, rc, rw) = if p.mute {
                ("MUTED", DISCORD_RED, DISCORD_RED, 3.4)
            } else if is_speaking {
                ("SPEAKING", DISCORD_GREEN, DISCORD_GREEN, 3.8)
            } else {
                ("ACTIVE", [105, 220, 148, 255], [88, 94, 108, 255], 2.2)
            };
            (
                p.display_name.as_str(),
                st,
                sc,
                rc,
                rw,
                Some(display_vol.clamp(0.0, 200.0)),
                format!("{}/{}", selected_idx + 1, total_count),
                p.mute,
            )
        } else {
            (
                if configured_server_name.is_empty() {
                    "Voice Call"
                } else {
                    configured_server_name
                },
                "NO SPEAKERS",
                [148, 155, 164, 255],
                [88, 101, 242, 180],
                2.2,
                None,
                "0/0".to_string(),
                false,
            )
        };

    let card_border = if is_speaking && !is_muted {
        [35, 165, 89, 140]
    } else if is_muted {
        [242, 63, 67, 130]
    } else {
        [255, 255, 255, 26]
    };
    draw_dial_glass_card(&mut pm, card_border, effect);

    let av_cx = 37.0;
    let av_cy = 50.0;
    let av_d = 54.0;
    let av_pm = if !connected {
        bank.load_named_scaled("call_mixer_disconnected.png", 64, 64)
            .map(|a| (*a).clone())
    } else if participant.is_some() {
        avatar_path.and_then(|p| load_image_scaled(p, 64, 64))
    } else {
        server_icon_path
            .and_then(|p| load_image_scaled(p, 64, 64))
            .or_else(|| bank.load_named_scaled("call_mixer.png", 64, 64).map(|a| (*a).clone()))
    }
    .unwrap_or_else(|| {
        let mut f = Pixmap::new(64, 64).unwrap();
        fill_rounded_rect(&mut f, 0.0, 0.0, 64.0, 64.0, 0.0, DISCORD_BLURPLE);
        draw_symbolic_icon(&mut f, SymIcon::Headset, 32.0, 32.0, 32, [255, 255, 255, 240]);
        f
    });

    blit_pixmap_circular(&mut pm, &av_pm, av_cx, av_cy, av_d);
    stroke_circle(&mut pm, av_cx, av_cy, av_d * 0.5 + 1.4, ring_col, ring_w);

    if is_muted {
        fill_circle(&mut pm, av_cx + 19.0, av_cy + 19.0, 9.5, DISCORD_RED);
        draw_symbolic_icon(&mut pm, SymIcon::VolumeMuted, av_cx + 19.0, av_cy + 19.0, 12, [255, 255, 255, 255]);
    }

    let rx = 74.0;
    let max_x = 188.0;

    let cnt_w = measure_text_width(&count_str, 11.5, true);
    draw_text(
        &mut pm,
        &count_str,
        max_x,
        26.0,
        11.5,
        38.0,
        true,
        TextAlign::Right,
        [152, 160, 174, 255],
        true,
    );
    draw_text(
        &mut pm,
        header,
        rx,
        26.5,
        14.0,
        (max_x - rx - cnt_w - 6.0).max(40.0),
        true,
        TextAlign::Left,
        [255, 255, 255, 255],
        true,
    );

    let bar_x = rx;
    let bar_y = 46.0;
    let bar_h = 12.0;
    let bar_w = max_x - rx;
    fill_rounded_rect(&mut pm, bar_x, bar_y, bar_w, bar_h, 6.0, [42, 46, 56, 230]);

    let mid_x = bar_x + bar_w * 0.5;
    stroke_line(&mut pm, mid_x, bar_y - 1.0, mid_x, bar_y + bar_h + 1.0, [255, 255, 255, 75], 1.2);

    if let Some(vol) = vol_opt {
        let frac = (vol / 200.0).clamp(0.0, 1.0);
        if frac > 0.005 {
            let fill_w = (bar_w * frac).max(8.0).min(bar_w);
            let bar_col = if is_muted {
                [130, 134, 146, 220]
            } else if vol > 100.0 {
                [124, 134, 255, 255]
            } else {
                DISCORD_BLURPLE
            };
            fill_rounded_rect(&mut pm, bar_x, bar_y, fill_w, bar_h, 6.0, bar_col);
        }
    }

    draw_text(
        &mut pm,
        status_str,
        rx,
        80.0,
        11.5,
        74.0,
        true,
        TextAlign::Left,
        status_col,
        true,
    );
    let vol_lbl = match vol_opt {
        Some(v) => format!("{}%", v.round() as u32),
        None => "--%".to_string(),
    };
    draw_text(
        &mut pm,
        &vol_lbl,
        max_x,
        80.5,
        13.5,
        46.0,
        true,
        TextAlign::Right,
        if is_muted { [152, 158, 170, 255] } else { [238, 242, 248, 255] },
        true,
    );

    if hold_progress > 0.01 {
        let hw = (180.0 * hold_progress.clamp(0.0, 1.0)).max(4.0);
        fill_rounded_rect(&mut pm, 10.0, 91.0, hw, 3.5, 1.75, DISCORD_BLURPLE);
    }

    pm
}

/// Renders Call Mixer square LCD Key (144×144) when placed on a standard key slot.
#[allow(clippy::too_many_arguments)]
pub fn render_call_mixer_key(
    bank: &AssetBank,
    connected: bool,
    in_matching_call: bool,
    configured_server_name: &str,
    server_icon_path: Option<&Path>,
    participant: Option<&CallParticipant>,
    avatar_path: Option<&Path>,
    is_speaking: bool,
    display_vol: f32,
    selected_idx: usize,
    total_count: usize,
    active_clip: Option<&ClipPlayback>,
    effect: Option<OneShotEffect>,
) -> Pixmap {
    if !connected {
        return render_animated_or_static_key(
            bank,
            "call_mixer_disconnected.png",
            None,
            None,
            None,
            effect,
            0.0,
        );
    }
    if !in_matching_call || participant.is_none() {
        return render_animated_or_static_key(
            bank,
            "call_mixer.png",
            Some((AnimClip::CallMixer, 0)),
            server_icon_path,
            active_clip,
            effect,
            0.0,
        );
    }
    let p = participant.unwrap();
    let mut base = Pixmap::new(144, 144).unwrap();
    fill_rounded_rect(&mut base, 0.0, 0.0, 144.0, 144.0, 0.0, [24, 26, 33, 255]);

    let ring_col = if p.mute {
        DISCORD_RED
    } else if is_speaking {
        DISCORD_GREEN
    } else {
        DISCORD_BLURPLE
    };
    let av_pm = avatar_path
        .and_then(|path| load_image_scaled(path, 72, 72))
        .unwrap_or_else(|| {
            let mut f = Pixmap::new(72, 72).unwrap();
            fill_rounded_rect(&mut f, 0.0, 0.0, 72.0, 72.0, 0.0, DISCORD_BLURPLE);
            draw_symbolic_icon(&mut f, SymIcon::Headset, 36.0, 36.0, 36, [255, 255, 255, 240]);
            f
        });
    blit_pixmap_circular(&mut base, &av_pm, 72.0, 44.0, 62.0);
    stroke_circle(&mut base, 72.0, 44.0, 32.5, ring_col, if is_speaking || p.mute { 3.5 } else { 2.2 });

    let name = if p.display_name.is_empty() {
        configured_server_name
    } else {
        p.display_name.as_str()
    };
    draw_text(&mut base, name, 72.0, 96.0, 13.5, 128.0, true, TextAlign::Center, [255, 255, 255, 255], true);

    fill_rounded_rect(&mut base, 16.0, 105.0, 112.0, 9.0, 4.5, [44, 48, 58, 255]);
    let frac = (display_vol / 200.0).clamp(0.0, 1.0);
    if frac > 0.01 {
        let col = if p.mute { [130, 134, 146, 255] } else { DISCORD_BLURPLE };
        fill_rounded_rect(&mut base, 16.0, 105.0, (112.0 * frac).max(8.0), 9.0, 4.5, col);
    }

    let bottom = if p.mute {
        format!("MUTED · {}/{}", selected_idx + 1, total_count)
    } else {
        format!("{}% · {}/{}", display_vol.round() as u32, selected_idx + 1, total_count)
    };
    draw_text(
        &mut base,
        &bottom,
        72.0,
        133.0,
        11.5,
        130.0,
        true,
        TextAlign::Center,
        if p.mute { DISCORD_RED } else { [186, 194, 208, 255] },
        true,
    );

    apply_key_oneshot_effect(&base, effect, 0.0)
}

/// Renders Stream Deck + 200×100 transparent Mic Input Volume / Mute dial strip.
pub fn render_mute_dial(
    connected: bool,
    muted: bool,
    input_vol: f32,
    effect: Option<OneShotEffect>,
) -> Pixmap {
    let mut pm = Pixmap::new(200, 100).unwrap();
    let accent = if !connected {
        [108, 116, 132, 255]
    } else if muted {
        DISCORD_RED
    } else {
        DISCORD_GREEN
    };
    draw_dial_glass_card(
        &mut pm,
        if muted && connected {
            [242, 63, 67, 140]
        } else {
            [255, 255, 255, 26]
        },
        effect,
    );

    let badge_bg = if !connected {
        [52, 56, 68, 210]
    } else if muted {
        [242, 63, 67, 52]
    } else {
        [35, 165, 89, 52]
    };
    fill_circle(&mut pm, 36.0, 50.0, 26.0, badge_bg);
    stroke_circle(&mut pm, 36.0, 50.0, 26.0, [accent[0], accent[1], accent[2], 185], 2.0);
    draw_symbolic_icon(
        &mut pm,
        if muted { SymIcon::MicMuted } else { SymIcon::Mic },
        36.0,
        50.0,
        28,
        if connected { accent } else { [130, 138, 152, 220] },
    );

    let rx = 74.0;
    let max_x = 188.0;
    draw_text(&mut pm, "MIC INPUT", rx, 26.5, 12.0, 68.0, true, TextAlign::Left, [242, 246, 252, 255], true);
    draw_text(
        &mut pm,
        if !connected {
            "OFFLINE"
        } else if muted {
            "MUTED"
        } else {
            "LIVE"
        },
        max_x,
        26.5,
        10.5,
        46.0,
        true,
        TextAlign::Right,
        accent,
        true,
    );

    let bar_w = max_x - rx;
    fill_rounded_rect(&mut pm, rx, 46.0, bar_w, 12.0, 6.0, [42, 46, 56, 230]);
    if connected {
        let frac = (input_vol / 100.0).clamp(0.0, 1.0);
        if frac > 0.005 {
            let col = if muted { [132, 136, 148, 220] } else { DISCORD_GREEN };
            fill_rounded_rect(&mut pm, rx, 46.0, (bar_w * frac).max(8.0), 12.0, 6.0, col);
        }
    }

    draw_text(
        &mut pm,
        if connected { "Press: Mute" } else { "Disconnected" },
        rx,
        80.0,
        11.0,
        74.0,
        false,
        TextAlign::Left,
        [154, 162, 176, 255],
        true,
    );
    let pct = if connected {
        format!("{}%", input_vol.round() as u32)
    } else {
        "--%".to_string()
    };
    draw_text(
        &mut pm,
        &pct,
        max_x,
        80.5,
        14.0,
        46.0,
        true,
        TextAlign::Right,
        [244, 247, 252, 255],
        true,
    );
    pm
}

/// Renders Stream Deck + 200×100 transparent Voice Output Volume / Deafen dial strip.
pub fn render_deafen_dial(
    connected: bool,
    deaf: bool,
    output_vol: f32,
    effect: Option<OneShotEffect>,
) -> Pixmap {
    let mut pm = Pixmap::new(200, 100).unwrap();
    let accent = if !connected {
        [108, 116, 132, 255]
    } else if deaf {
        DISCORD_RED
    } else {
        DISCORD_BLURPLE
    };
    draw_dial_glass_card(
        &mut pm,
        if deaf && connected {
            [242, 63, 67, 140]
        } else {
            [255, 255, 255, 26]
        },
        effect,
    );

    let badge_bg = if !connected {
        [52, 56, 68, 210]
    } else if deaf {
        [242, 63, 67, 52]
    } else {
        [88, 101, 242, 56]
    };
    fill_circle(&mut pm, 36.0, 50.0, 26.0, badge_bg);
    stroke_circle(&mut pm, 36.0, 50.0, 26.0, [accent[0], accent[1], accent[2], 195], 2.0);
    draw_symbolic_icon(
        &mut pm,
        if deaf {
            SymIcon::HeadphonesMuted
        } else {
            SymIcon::Headphones
        },
        36.0,
        50.0,
        28,
        if connected {
            if deaf { DISCORD_RED } else { [156, 166, 255, 255] }
        } else {
            [130, 138, 152, 220]
        },
    );

    let rx = 74.0;
    let max_x = 188.0;
    draw_text(&mut pm, "VOICE OUT", rx, 26.5, 12.0, 68.0, true, TextAlign::Left, [242, 246, 252, 255], true);
    draw_text(
        &mut pm,
        if !connected {
            "OFFLINE"
        } else if deaf {
            "DEAF"
        } else {
            "ACTIVE"
        },
        max_x,
        26.5,
        10.5,
        46.0,
        true,
        TextAlign::Right,
        if deaf { DISCORD_RED } else if connected { [156, 166, 255, 255] } else { accent },
        true,
    );

    let bar_w = max_x - rx;
    fill_rounded_rect(&mut pm, rx, 46.0, bar_w, 12.0, 6.0, [42, 46, 56, 230]);
    let mid_x = rx + bar_w * 0.5;
    stroke_line(&mut pm, mid_x, 45.0, mid_x, 59.0, [255, 255, 255, 75], 1.2);
    if connected {
        let frac = (output_vol / 200.0).clamp(0.0, 1.0);
        if frac > 0.005 {
            let col = if deaf { [132, 136, 148, 220] } else { DISCORD_BLURPLE };
            fill_rounded_rect(&mut pm, rx, 46.0, (bar_w * frac).max(8.0), 12.0, 6.0, col);
        }
    }

    draw_text(
        &mut pm,
        if connected { "Press: Deafen" } else { "Disconnected" },
        rx,
        80.0,
        11.0,
        74.0,
        false,
        TextAlign::Left,
        [154, 162, 176, 255],
        true,
    );
    let pct = if connected {
        format!("{}%", output_vol.round() as u32)
    } else {
        "--%".to_string()
    };
    draw_text(
        &mut pm,
        &pct,
        max_x,
        80.5,
        14.0,
        46.0,
        true,
        TextAlign::Right,
        [244, 247, 252, 255],
        true,
    );
    pm
}

/// Renders Stream Deck + 200×100 transparent Voice Channel Carousel dial strip.
pub fn render_voice_channel_dial(
    connected: bool,
    server_name: &str,
    channels: &[ChannelInfo],
    cursor: usize,
    active_channel_id: Option<&str>,
    effect: Option<OneShotEffect>,
) -> Pixmap {
    let mut pm = Pixmap::new(200, 100).unwrap();

    if !connected || channels.is_empty() {
        draw_dial_glass_card(&mut pm, [255, 255, 255, 24], effect);
        draw_symbolic_icon(&mut pm, SymIcon::CallStart, 100.0, 36.0, 26, [120, 128, 144, 220]);
        draw_text(
            &mut pm,
            if !connected {
                "Discord Offline"
            } else if server_name.is_empty() {
                "Select a Server"
            } else {
                "No Voice Channels"
            },
            100.0,
            68.0,
            13.0,
            176.0,
            true,
            TextAlign::Center,
            [164, 172, 186, 255],
            true,
        );
        return pm;
    }

    let idx = cursor % channels.len();
    let ch = &channels[idx];
    let is_active = active_channel_id == Some(ch.id.as_str());
    let accent = if is_active { DISCORD_GREEN } else { DISCORD_BLURPLE };

    draw_dial_glass_card(
        &mut pm,
        if is_active {
            [35, 165, 89, 150]
        } else {
            [255, 255, 255, 26]
        },
        effect,
    );

    draw_symbolic_icon(&mut pm, SymIcon::CallStart, 22.0, 22.0, 16, accent);
    let top_lbl = if is_active {
        "CONNECTED"
    } else if !server_name.is_empty() {
        server_name
    } else {
        "VOICE CHANNEL"
    };
    draw_text(
        &mut pm,
        top_lbl,
        35.0,
        26.0,
        11.0,
        116.0,
        true,
        TextAlign::Left,
        if is_active { DISCORD_GREEN } else { [164, 174, 255, 255] },
        true,
    );
    draw_text(
        &mut pm,
        &format!("{}/{}", idx + 1, channels.len()),
        186.0,
        26.0,
        11.0,
        42.0,
        true,
        TextAlign::Right,
        [148, 156, 172, 255],
        true,
    );

    draw_text(
        &mut pm,
        &ch.name,
        100.0,
        58.0,
        16.5,
        174.0,
        true,
        TextAlign::Center,
        [255, 255, 255, 255],
        true,
    );

    let n = channels.len().min(10);
    let total_w = (n as f32 - 1.0) * 11.0;
    let sx = 100.0 - total_w * 0.5;
    for i in 0..n {
        let on = i == (idx % n);
        let r = if on { 3.2 } else { 2.0 };
        let col = if on { accent } else { [255, 255, 255, 76] };
        fill_circle(&mut pm, sx + i as f32 * 11.0, 82.0, r, col);
    }

    pm
}

/// Generates visual showcase PNG screenshots (`01-keys.png` and `02-dials.png`) via `--generate-assets <dir>`.
pub fn generate_store_assets(out_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(out_dir).map_err(|e| format!("mkdir failed: {e}"))?;
    let bank = AssetBank::new(None);

    // 1. 01-keys.png (5x2 Stream Deck showcase grid of all 10 Discord keys with bespoke animated frames)
    let mut keys_canvas = Pixmap::new(960, 480).ok_or("keys pixmap")?;
    fill_rounded_rect(&mut keys_canvas, 0.0, 0.0, 960.0, 480.0, 0.0, [14, 16, 22, 255]);
    draw_text(
        &mut keys_canvas,
        "Discord for Ballista · 10 Native Actions + One-Shot Animations",
        480.0,
        42.0,
        21.0,
        900.0,
        true,
        TextAlign::Center,
        [244, 247, 252, 255],
        true,
    );

    let demo_participant = CallParticipant {
        user_id: "1".into(),
        username: "alex".into(),
        display_name: "Alex".into(),
        avatar_hash: None,
        volume: 115,
        mute: false,
        is_bot: false,
        suppressed: false,
    };

    let mut sound_mid = ClipPlayback::soundboard_blast();
    sound_mid.cursor = 8;
    let mut text_mid = ClipPlayback::text_channel_ping();
    text_mid.cursor = 6;

    let key_tiles: Vec<(&str, &str, Pixmap)> = vec![
        ("Mute", "mute", render_animated_or_static_key(&bank, "mute.png", Some((AnimClip::Mute, 40)), None, None, None, 0.0)),
        ("Deafen", "deafen", render_animated_or_static_key(&bank, "deafen.png", Some((AnimClip::Deafen, 40)), None, None, None, 0.0)),
        ("Push to Talk", "Talking", render_animated_or_static_key(&bank, "push_to_talk_talking.png", Some((AnimClip::PushToTalk, 33)), None, None, None, 0.0)),
        ("Input Mode", "Voice Activity", render_animated_or_static_key(&bank, "input_voice_activity.png", Some((AnimClip::InputMode, 0)), None, None, None, 0.0)),
        ("Soundboard", "Airhorn", render_soundboard_key(&bank, true, None, Some(&sound_mid), None)),
        ("Voice Channel", "Squad Voice", render_animated_or_static_key(&bank, "voice_channel_active.png", None, None, None, None, 0.0)),
        ("Text Channel", "#general", render_animated_or_static_key(&bank, "text_channel.png", Some((AnimClip::TextChannel, 0)), None, Some(&text_mid), None, 0.0)),
        ("Server Status", "", render_server_status_key(&bank, true, true, None, 12, 248, None, None)),
        ("Notifications", "", render_notification_key(&bank, true, 5, None, false, None, None, 0.0)),
        ("Call Mixer", "", render_call_mixer_key(&bank, true, true, "Squad", None, Some(&demo_participant), None, true, 115.0, 0, 4, None, None)),
    ];

    let gap_x = 176;
    let gap_y = 196;
    let start_x = 56;
    let start_y = 70;
    for (idx, (caption, key_lbl, tile)) in key_tiles.iter().enumerate() {
        let col = (idx % 5) as i32;
        let row = (idx / 5) as i32;
        let x = start_x + col * gap_x;
        let y = start_y + row * gap_y;

        fill_rounded_rect(&mut keys_canvas, (x - 4) as f32, (y - 4) as f32, 152.0, 152.0, 20.0, [28, 31, 42, 255]);
        blit_pixmap(&mut keys_canvas, tile, x, y);
        if !key_lbl.is_empty() {
            draw_text(
                &mut keys_canvas,
                key_lbl,
                (x + 72) as f32,
                (y + 135) as f32,
                13.0,
                132.0,
                true,
                TextAlign::Center,
                [255, 255, 255, 255],
                true,
            );
        }
        draw_text(
            &mut keys_canvas,
            caption,
            (x + 72) as f32,
            (y + 168) as f32,
            13.0,
            150.0,
            false,
            TextAlign::Center,
            [170, 178, 194, 255],
            false,
        );
    }
    let keys_png = crate::protocol::pixmap_to_png(&keys_canvas).ok_or("encode keys png")?;
    std::fs::write(out_dir.join("01-keys.png"), keys_png).map_err(|e| format!("write keys: {e}"))?;

    // 2. 02-dials.png (Stream Deck + 4-Dial Touch Strip showcase)
    let mut dials_canvas = Pixmap::new(880, 220).ok_or("dials pixmap")?;
    fill_rounded_rect(&mut dials_canvas, 0.0, 0.0, 880.0, 220.0, 0.0, [14, 16, 22, 255]);
    draw_text(
        &mut dials_canvas,
        "Stream Deck + Touch Strip · Call Mixer, Mic Input, Voice Output & Voice Carousel",
        440.0,
        36.0,
        17.0,
        840.0,
        true,
        TextAlign::Center,
        [244, 247, 252, 255],
        true,
    );

    fill_rounded_rect(&mut dials_canvas, 34.0, 62.0, 812.0, 112.0, 18.0, [26, 30, 46, 255]);
    stroke_rounded_rect(&mut dials_canvas, 34.0, 62.0, 812.0, 112.0, 18.0, [88, 101, 242, 95], 1.5);

    let demo_channels = vec![
        ChannelInfo { id: "10".into(), name: "Lobby".into(), kind: 2 },
        ChannelInfo { id: "11".into(), name: "Squad Voice".into(), kind: 2 },
        ChannelInfo { id: "12".into(), name: "AFK".into(), kind: 2 },
    ];

    let d0 = render_call_mixer_dial(
        &bank,
        true,
        true,
        "Squad",
        None,
        Some(&demo_participant),
        None,
        true,
        115.0,
        1,
        4,
        None,
        0.0,
    );
    let d1 = render_mute_dial(true, false, 88.0, None);
    let d2 = render_deafen_dial(true, false, 125.0, None);
    let d3 = render_voice_channel_dial(true, "Squad Server", &demo_channels, 1, Some("11"), None);

    for (i, dpm) in [d0, d1, d2, d3].iter().enumerate() {
        blit_pixmap(&mut dials_canvas, dpm, 40 + (i as i32) * 200, 68);
    }

    let labels = ["Call Mixer (Speaking)", "Mic Input Volume", "Voice Output Volume", "Voice Channel Carousel"];
    for (i, lbl) in labels.iter().enumerate() {
        draw_text(
            &mut dials_canvas,
            lbl,
            140.0 + (i as f32) * 200.0,
            198.0,
            12.5,
            190.0,
            false,
            TextAlign::Center,
            [170, 178, 194, 255],
            false,
        );
    }

    let dials_png = crate::protocol::pixmap_to_png(&dials_canvas).ok_or("encode dials png")?;
    std::fs::write(out_dir.join("02-dials.png"), dials_png).map_err(|e| format!("write dials: {e}"))?;

    let _ = DiscordState::default();
    Ok(())
}
