use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::ImageEncoder;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use tiny_skia::Pixmap;

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
pub struct BridgeConfigRow {
    pub index: usize,
    #[serde(rename = "type")]
    pub row_type: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default = "default_true")]
    pub visible: bool,
    #[serde(default = "default_true")]
    pub sensitive: bool,
    #[serde(default = "default_true")]
    pub editable: bool,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub selected: usize,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub value: f64,
    #[serde(default)]
    pub min: f64,
    #[serde(default)]
    pub max: f64,
    #[serde(default)]
    pub step: f64,
    #[serde(default)]
    pub digits: u32,
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub button_icon: String,
    #[serde(default)]
    pub button_label: String,
    #[serde(default)]
    pub suggested: bool,
}

impl BridgeConfigRow {
    pub fn new(index: usize, row_type: &str, title: &str) -> Self {
        Self {
            index,
            row_type: row_type.to_string(),
            title: title.to_string(),
            subtitle: String::new(),
            visible: true,
            sensitive: true,
            editable: true,
            options: Vec::new(),
            selected: 0,
            active: false,
            text: String::new(),
            value: 0.0,
            min: 0.0,
            max: 100.0,
            step: 1.0,
            digits: 0,
            color: "#5865f2".to_string(),
            button_icon: String::new(),
            button_label: String::new(),
            suggested: false,
        }
    }
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct BridgeActionStateMeta {
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub default_icon: String,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct BridgeActionMeta {
    pub action_id: String,
    pub action_name: String,
    #[serde(default)]
    pub icon_path: String,
    #[serde(default)]
    pub icon_name: String,
    #[serde(default = "default_true")]
    pub supports_key: bool,
    #[serde(default = "default_true")]
    pub supports_dial: bool,
    #[serde(default = "default_true")]
    pub supports_touchscreen: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<BridgeActionStateMeta>,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize, Default)]
pub struct BridgeCommand {
    pub cmd: String,
    #[serde(default)]
    pub plugin_id: Option<String>,
    #[serde(default)]
    pub plugin_path: Option<String>,
    #[serde(default)]
    pub slot: Option<String>,
    #[serde(default)]
    pub action_id: Option<String>,
    #[serde(default)]
    pub settings: Option<HashMap<String, Value>>,
    #[serde(default)]
    pub event: Option<String>,
    #[serde(default)]
    pub delta: Option<i32>,
    #[serde(default)]
    pub index: Option<usize>,
    #[serde(default)]
    pub selected: Option<usize>,
    #[serde(default)]
    pub active: Option<bool>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub value: Option<f64>,
    #[serde(default)]
    pub trigger_button: Option<bool>,
    #[serde(default)]
    pub norm_x: Option<f64>,
    #[serde(default)]
    pub norm_y: Option<f64>,
}

#[allow(dead_code)]
#[derive(Debug, Serialize, Clone)]
#[serde(tag = "event")]
pub enum BridgeEvent {
    #[serde(rename = "plugin_initialized")]
    PluginInitialized {
        plugin_id: String,
        plugin_name: String,
        has_settings: bool,
        selector_icon_path: String,
        selector_icon_name: String,
        actions: Vec<BridgeActionMeta>,
    },
    #[serde(rename = "set_media")]
    SetMedia {
        slot: String,
        media_path: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        size: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        state: Option<usize>,
    },
    #[serde(rename = "set_state")]
    SetState { slot: String, state: usize },
    #[serde(rename = "set_frame")]
    SetFrame {
        slot: String,
        data: String,
        format: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        width: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        height: Option<u32>,
    },
    #[serde(rename = "set_label")]
    SetLabel {
        slot: String,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        font_size: Option<u32>,
    },
    #[serde(rename = "set_settings")]
    SetSettings {
        slot: String,
        settings: HashMap<String, Value>,
    },
    #[serde(rename = "action_config_rows")]
    ActionConfigRows {
        slot: String,
        rows: Vec<BridgeConfigRow>,
    },
    #[serde(rename = "plugin_settings_rows")]
    PluginSettingsRows {
        plugin_id: String,
        rows: Vec<BridgeConfigRow>,
    },
    #[serde(rename = "show_error")]
    ShowError { slot: String, duration: i32 },
    #[serde(rename = "notification")]
    Notification {
        icon: String,
        title: String,
        body: String,
    },
}

pub fn encode_base64(input: &[u8]) -> String {
    const CHARS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(((input.len() + 2) / 3) * 4);
    let mut chunks = input.chunks_exact(3);
    for chunk in &mut chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(CHARS[((n >> 18) & 0x3F) as usize] as char);
        out.push(CHARS[((n >> 12) & 0x3F) as usize] as char);
        out.push(CHARS[((n >> 6) & 0x3F) as usize] as char);
        out.push(CHARS[(n & 0x3F) as usize] as char);
    }
    let rem = chunks.remainder();
    if rem.len() == 1 {
        let n = (rem[0] as u32) << 16;
        out.push(CHARS[((n >> 18) & 0x3F) as usize] as char);
        out.push(CHARS[((n >> 12) & 0x3F) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem.len() == 2 {
        let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
        out.push(CHARS[((n >> 18) & 0x3F) as usize] as char);
        out.push(CHARS[((n >> 12) & 0x3F) as usize] as char);
        out.push(CHARS[((n >> 6) & 0x3F) as usize] as char);
        out.push('=');
    }
    out
}

/// Converts a tiny-skia premultiplied RGBA Pixmap into a compact, fast lossless RGBA PNG
/// preserving full alpha transparency so Ballista composites Touch Strip wallpapers seamlessly.
pub fn pixmap_to_png(pm: &Pixmap) -> Option<Vec<u8>> {
    let w = pm.width();
    let h = pm.height();
    let src = pm.data();
    let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in src.chunks_exact(4) {
        let a = px[3];
        if a == 255 {
            rgba.extend_from_slice(px);
        } else if a == 0 {
            rgba.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            let a32 = a as u32;
            let half = a32 / 2;
            rgba.push((((px[0] as u32) * 255 + half) / a32).min(255) as u8);
            rgba.push((((px[1] as u32) * 255 + half) / a32).min(255) as u8);
            rgba.push((((px[2] as u32) * 255 + half) / a32).min(255) as u8);
            rgba.push(a);
        }
    }
    let mut out = Vec::with_capacity(6144);
    let enc = PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Sub);
    enc.write_image(&rgba, w, h, image::ExtendedColorType::Rgba8).ok()?;
    Some(out)
}

#[derive(Clone)]
pub struct HostEmitter {
    lock: Arc<Mutex<()>>,
}

impl HostEmitter {
    pub fn new() -> Self {
        Self {
            lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn emit(&self, ev: &BridgeEvent) {
        if let Ok(line) = serde_json::to_string(ev) {
            let _guard = self.lock.lock().unwrap();
            let mut out = io::stdout().lock();
            let _ = out.write_all(line.as_bytes());
            let _ = out.write_all(b"\n");
            let _ = out.flush();
        }
    }

    pub fn set_media(&self, slot: &str, media_path: &str, size: Option<f64>) {
        self.emit(&BridgeEvent::SetMedia {
            slot: slot.to_string(),
            media_path: media_path.to_string(),
            size,
            state: None,
        });
    }

    pub fn set_media_for_state(&self, slot: &str, state: usize, media_path: &str, size: Option<f64>) {
        self.emit(&BridgeEvent::SetMedia {
            slot: slot.to_string(),
            media_path: media_path.to_string(),
            size,
            state: Some(state),
        });
    }

    pub fn set_state(&self, slot: &str, state: usize) {
        self.emit(&BridgeEvent::SetState {
            slot: slot.to_string(),
            state,
        });
    }

    pub fn set_frame_pixmap(&self, slot: &str, pm: &Pixmap) {
        if let Some(png) = pixmap_to_png(pm) {
            self.set_frame_png_b64(slot, encode_base64(&png));
        }
    }

    pub fn set_frame_png_b64(&self, slot: &str, data: String) {
        self.emit(&BridgeEvent::SetFrame {
            slot: slot.to_string(),
            data,
            format: "png".to_string(),
            width: None,
            height: None,
        });
    }

    pub fn set_label(&self, slot: &str, position: &str, text: &str, font_size: Option<u32>) {
        self.emit(&BridgeEvent::SetLabel {
            slot: slot.to_string(),
            text: text.to_string(),
            position: Some(position.to_string()),
            color: None,
            font_size,
        });
    }

    pub fn set_settings(&self, slot: &str, settings: HashMap<String, Value>) {
        self.emit(&BridgeEvent::SetSettings {
            slot: slot.to_string(),
            settings,
        });
    }

    #[allow(dead_code)]
    pub fn show_error(&self, slot: &str, duration: i32) {
        self.emit(&BridgeEvent::ShowError {
            slot: slot.to_string(),
            duration,
        });
    }

    pub fn notify(&self, title: &str, body: &str) {
        self.emit(&BridgeEvent::Notification {
            icon: "user-available-symbolic".to_string(),
            title: title.to_string(),
            body: body.to_string(),
        });
    }
}
