use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use tiny_skia::Pixmap;

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymIcon {
    Discord,
    Mic,
    MicMuted,
    MicHigh,
    Headphones,
    HeadphonesMuted,
    Headset,
    VolumeHigh,
    VolumeMuted,
    CallStart,
    Alarm,
    Music,
    Chat,
    Server,
}

fn svg_source(icon: SymIcon) -> &'static str {
    match icon {
        SymIcon::Discord => include_str!("../assets/discord-symbolic.svg"),
        SymIcon::Mic => include_str!("../assets/icons/audio-input-microphone-symbolic.svg"),
        SymIcon::MicMuted => include_str!("../assets/icons/microphone-sensitivity-muted-symbolic.svg"),
        SymIcon::MicHigh => include_str!("../assets/icons/microphone-sensitivity-high-symbolic.svg"),
        SymIcon::Headphones => include_str!("../assets/icons/audio-headphones-symbolic.svg"),
        SymIcon::HeadphonesMuted => include_str!("../assets/icons/headphones-muted-symbolic.svg"),
        SymIcon::Headset => include_str!("../assets/icons/audio-headset-symbolic.svg"),
        SymIcon::VolumeHigh => include_str!("../assets/icons/audio-volume-high-symbolic.svg"),
        SymIcon::VolumeMuted => include_str!("../assets/icons/audio-volume-muted-symbolic.svg"),
        SymIcon::CallStart => include_str!("../assets/icons/call-start-symbolic.svg"),
        SymIcon::Alarm => include_str!("../assets/icons/alarm-symbolic.svg"),
        SymIcon::Music => include_str!("../assets/icons/folder-music-symbolic.svg"),
        SymIcon::Chat => include_str!("../assets/icons/chat-message-new-symbolic.svg"),
        SymIcon::Server => include_str!("../assets/icons/network-server-symbolic.svg"),
    }
}

fn alpha_cache() -> &'static Mutex<HashMap<(SymIcon, u32), Arc<Vec<u8>>>> {
    static CACHE: OnceLock<Mutex<HashMap<(SymIcon, u32), Arc<Vec<u8>>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn rasterize_alpha_mask(icon: SymIcon, size_px: u32) -> Option<Arc<Vec<u8>>> {
    let px = size_px.clamp(8, 256);
    if let Ok(guard) = alpha_cache().lock() {
        if let Some(cached) = guard.get(&(icon, px)) {
            return Some(cached.clone());
        }
    }

    let opt = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_str(svg_source(icon), &opt).ok()?;
    let sz = tree.size();
    let sx = px as f32 / sz.width().max(1.0);
    let sy = px as f32 / sz.height().max(1.0);
    let scale = sx.min(sy);
    let ox = (px as f32 - sz.width() * scale) * 0.5;
    let oy = (px as f32 - sz.height() * scale) * 0.5;

    let mut tmp = resvg::tiny_skia::Pixmap::new(px, px)?;
    let tf = resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(ox, oy);
    resvg::render(&tree, tf, &mut tmp.as_mut());

    let mask: Vec<u8> = tmp.data().chunks_exact(4).map(|c| c[3]).collect();
    let arc = Arc::new(mask);
    if let Ok(mut guard) = alpha_cache().lock() {
        guard.insert((icon, px), arc.clone());
    }
    Some(arc)
}

fn composite_mask(
    pm: &mut Pixmap,
    mask: &[u8],
    s: i32,
    cx: f32,
    cy: f32,
    rgba: [u8; 4],
) {
    if rgba[3] == 0 {
        return;
    }
    let pw = pm.width() as i32;
    let ph = pm.height() as i32;
    let x0 = (cx - s as f32 * 0.5).round() as i32;
    let y0 = (cy - s as f32 * 0.5).round() as i32;

    let sr = rgba[0] as f32;
    let sg = rgba[1] as f32;
    let sb = rgba[2] as f32;
    let sa_mul = rgba[3] as f32 / 255.0;
    let dst = pm.data_mut();

    for my in 0..s {
        let dy = y0 + my;
        if dy < 0 || dy >= ph {
            continue;
        }
        let m_row = (my * s) as usize;
        let d_row = (dy * pw) as usize;
        for mx in 0..s {
            let ma = mask[m_row + mx as usize];
            if ma == 0 {
                continue;
            }
            let dx = x0 + mx;
            if dx < 0 || dx >= pw {
                continue;
            }
            let alpha = (ma as f32 / 255.0) * sa_mul;
            let inv = 1.0 - alpha;
            let idx = (d_row + dx as usize) * 4;
            let dr = dst[idx] as f32;
            let dg = dst[idx + 1] as f32;
            let db = dst[idx + 2] as f32;
            let da = dst[idx + 3] as f32;

            let new_a = (255.0 * alpha + da * inv).round().clamp(0.0, 255.0) as u8;
            dst[idx] = (sr * alpha + dr * inv).round().clamp(0.0, new_a as f32) as u8;
            dst[idx + 1] = (sg * alpha + dg * inv).round().clamp(0.0, new_a as f32) as u8;
            dst[idx + 2] = (sb * alpha + db * inv).round().clamp(0.0, new_a as f32) as u8;
            dst[idx + 3] = new_a;
        }
    }
}

pub fn draw_symbolic_icon(
    pm: &mut Pixmap,
    icon: SymIcon,
    cx: f32,
    cy: f32,
    size_px: u32,
    rgba: [u8; 4],
) {
    if rgba[3] == 0 {
        return;
    }
    let Some(mask) = rasterize_alpha_mask(icon, size_px) else {
        return;
    };
    let s = size_px.clamp(8, 256) as i32;
    let shadow_a = ((rgba[3] as f32) * 0.45).round().clamp(0.0, 255.0) as u8;
    if shadow_a > 6 {
        composite_mask(pm, &mask, s, cx + 0.8, cy + 1.3, [0, 0, 0, shadow_a]);
    }
    composite_mask(pm, &mask, s, cx, cy, rgba);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_embedded_symbolic_svgs_rasterize_cleanly() {
        let all = [
            SymIcon::Discord,
            SymIcon::Mic,
            SymIcon::MicMuted,
            SymIcon::MicHigh,
            SymIcon::Headphones,
            SymIcon::HeadphonesMuted,
            SymIcon::Headset,
            SymIcon::VolumeHigh,
            SymIcon::VolumeMuted,
            SymIcon::CallStart,
            SymIcon::Alarm,
            SymIcon::Music,
            SymIcon::Chat,
            SymIcon::Server,
        ];
        for icon in all {
            let mask = rasterize_alpha_mask(icon, 48).expect("icon should rasterize");
            assert_eq!(mask.len(), 48 * 48);
            assert!(
                mask.iter().any(|&a| a > 128),
                "icon {:?} rendered transparent",
                icon
            );
        }
    }
}
