//! Preferences in `settings.json`, the same file and field names the Python app used, so existing
//! settings carry over. A field with a missing or wrongly typed value falls back to its default.

use std::fs;
use std::io;
use std::path::Path;

use serde::Serialize;
use serde_json::{Map, Value};

pub const MOUSE4: &str = "Mouse 4";
pub const CTRL_WINDOWS: &str = "Ctrl + Windows";
pub const DEFAULT_TOGGLE: &str = "Ctrl+F8";
pub const MODELS: [(&str, &str); 2] = [("base", "Base"), ("small", "Small")];
pub const DEVICES: [&str; 2] = ["auto", "cpu"];
/// The longest idle time before Whisper is unloaded: one day.
pub const MAX_UNLOAD_MINUTES: u32 = 24 * 60;
const FILE: &str = "settings.json";

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Settings {
    pub model: String,
    pub device: String,
    pub microphone: String,
    pub hold: String,
    pub toggle: String,
    pub ctrl_windows_hold: bool,
    pub auto_paste: bool,
    pub remote_typing: bool,
    pub keep_history: bool,
    pub clean_fillers: bool,
    pub spoken_breaks: bool,
    pub show_indicator: bool,
    pub vocabulary: String,
    pub noise_reduction: bool,
    pub auto_gain: bool,
    /// Idle minutes before Whisper leaves memory. Zero keeps it loaded until it is unloaded by hand.
    pub unload_minutes: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            model: "small".into(),
            device: "auto".into(),
            microphone: String::new(),
            hold: MOUSE4.into(),
            toggle: DEFAULT_TOGGLE.into(),
            ctrl_windows_hold: true,
            auto_paste: true,
            remote_typing: false,
            keep_history: true,
            clean_fillers: true,
            spoken_breaks: false,
            show_indicator: true,
            vocabulary: String::new(),
            noise_reduction: true,
            auto_gain: true,
            unload_minutes: 3,
        }
    }
}

impl Settings {
    /// The settings with every field in `values` that has the right type applied, then validated.
    pub fn merged(&self, values: &Map<String, Value>) -> Settings {
        let mut result = self.clone();
        let text = |key: &str, field: &mut String| {
            if let Some(Value::String(value)) = values.get(key) {
                *field = value.clone();
            }
        };
        text("model", &mut result.model);
        text("device", &mut result.device);
        text("microphone", &mut result.microphone);
        text("hold", &mut result.hold);
        text("toggle", &mut result.toggle);
        text("vocabulary", &mut result.vocabulary);
        let flag = |key: &str, field: &mut bool| {
            if let Some(Value::Bool(value)) = values.get(key) {
                *field = *value;
            }
        };
        flag("ctrl_windows_hold", &mut result.ctrl_windows_hold);
        flag("auto_paste", &mut result.auto_paste);
        flag("remote_typing", &mut result.remote_typing);
        flag("keep_history", &mut result.keep_history);
        flag("clean_fillers", &mut result.clean_fillers);
        flag("spoken_breaks", &mut result.spoken_breaks);
        flag("show_indicator", &mut result.show_indicator);
        flag("noise_reduction", &mut result.noise_reduction);
        flag("auto_gain", &mut result.auto_gain);
        if let Some(minutes) = values.get("unload_minutes").and_then(Value::as_u64)
            && minutes <= u64::from(MAX_UNLOAD_MINUTES)
        {
            result.unload_minutes = minutes as u32;
        }

        if !MODELS.iter().any(|(key, _)| *key == result.model) {
            result.model = "small".into();
        }
        if !DEVICES.contains(&result.device.as_str()) {
            result.device = "auto".into();
        }
        if result.hold.matches('+').count() > 1 {
            result.hold = MOUSE4.into();
        }
        if result.toggle.matches('+').count() > 1 {
            result.toggle = DEFAULT_TOGGLE.into();
        }
        result
    }

    /// The display name of the selected model, such as "Small".
    pub fn model_name(&self) -> &'static str {
        MODELS.iter().find(|(key, _)| *key == self.model).map_or("Small", |(_, name)| name)
    }
}

/// Load the settings in `directory`. A missing or unreadable file gives the defaults.
pub fn load(directory: &Path) -> Settings {
    let values =
        fs::read_to_string(directory.join(FILE)).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok());
    match values {
        Some(Value::Object(values)) => Settings::default().merged(&values),
        _ => Settings::default(),
    }
}

/// Save the settings in `directory`, replacing the file in one step so a crash never leaves half of it.
pub fn save(directory: &Path, settings: &Settings) -> io::Result<()> {
    let target = directory.join(FILE);
    let pending = target.with_extension("tmp");
    fs::write(&pending, serde_json::to_string_pretty(settings)?)?;
    fs::rename(&pending, &target)
}
