use whisper_flow::settings::{Settings, load, save};

#[test]
fn missing_file_gives_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let settings = load(dir.path());
    assert_eq!(settings.model, "small");
    assert_eq!(settings.device, "auto");
    assert_eq!(settings.hold, "Mouse 4");
    assert_eq!(settings.toggle, "Ctrl+F8");
    assert!(settings.auto_paste && settings.keep_history && settings.ctrl_windows_hold);
    assert!(!settings.remote_typing && !settings.spoken_breaks);
}

#[test]
fn python_settings_file_carries_over_and_bad_values_fall_back() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("settings.json"),
        r#"{"model": "base", "device": "tpu", "microphone": "USB Mic [2]", "hold": "Ctrl+Alt+F9",
            "toggle": "Alt+F9", "auto_paste": "yes", "remote_typing": true, "vocabulary": "open eye => OpenAI",
            "keep_history": false, "unknown": 1}"#,
    )
    .unwrap();
    let settings = load(dir.path());
    assert_eq!(settings.model, "base");
    assert_eq!(settings.device, "auto", "unknown device");
    assert_eq!(settings.microphone, "USB Mic [2]");
    assert_eq!(settings.hold, "Mouse 4", "three-key chord is not offered");
    assert_eq!(settings.toggle, "Alt+F9");
    assert!(settings.auto_paste, "wrong type keeps the default");
    assert!(settings.remote_typing);
    assert!(!settings.keep_history);
    assert_eq!(settings.vocabulary, "open eye => OpenAI");
}

#[test]
fn unload_minutes_accepts_zero_to_a_day_and_ignores_anything_else() {
    let merge = |value: serde_json::Value| {
        Settings::default().merged(serde_json::json!({ "unload_minutes": value }).as_object().unwrap()).unload_minutes
    };
    assert_eq!(Settings::default().unload_minutes, 3);
    assert_eq!(merge(0.into()), 0);
    assert_eq!(merge(15.into()), 15);
    assert_eq!(merge(1440.into()), 1440);
    for bad in [1441.into(), (-1).into(), 2.5.into(), u64::MAX.into(), "10".into(), serde_json::Value::Null] {
        assert_eq!(merge(bad), 3);
    }
}

#[test]
fn corrupt_file_gives_defaults() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("settings.json"), "{not json").unwrap();
    assert_eq!(load(dir.path()), Settings::default());
}

#[test]
fn saved_settings_load_back_with_python_field_names() {
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings {
        model: "base".into(),
        vocabulary: "Café\nYeti Orb".into(),
        auto_paste: false,
        unload_minutes: 0,
        ..Settings::default()
    };
    save(dir.path(), &settings).unwrap();
    assert_eq!(load(dir.path()), settings);
    let text = std::fs::read_to_string(dir.path().join("settings.json")).unwrap();
    assert!(text.contains("\"ctrl_windows_hold\": true"));
    assert!(text.contains("Café"));
    assert!(!dir.path().join("settings.tmp").exists());
}
