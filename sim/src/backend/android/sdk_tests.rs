use super::*;
use crate::backend::android::pretend_sdk as pretend;

/// What is found with `root` as the SDK and nothing else to find.
fn found(root: &Path) -> Facts {
    let root = root.to_path_buf();
    let facts = Facts::of_tools(&move |key| (key == "ANDROID_HOME").then(|| root.clone()));
    Facts { mac: true, apple_silicon: true, android_command: false, ..facts }
}

#[test]
fn with_everything_there_emulators_are_live() {
    let sdk = tempfile::tempdir().unwrap();
    pretend::install(sdk.path());
    let support = found(sdk.path()).support();
    assert_eq!((support.level, support.why), (SupportLevel::Live, None));
    assert_eq!(support.tools.as_deref(), Some("Android emulator 37.3.10"));
}

#[test]
fn whatever_is_missing_is_named_with_how_to_get_it() {
    let sdk = tempfile::tempdir().unwrap();
    let says = |facts: &Facts, what: &[&str]| {
        let support = facts.support();
        let why = support.why.unwrap();
        assert_eq!(support.level, SupportLevel::None, "{why}");
        for what in what {
            assert!(why.contains(what), "{why}");
        }
    };
    says(&Facts { mac: true, apple_silicon: true, ..Default::default() }, &["tools aren't installed", "Android Studio"]);
    std::fs::create_dir(sdk.path().join("system-images")).unwrap();
    says(&found(sdk.path()), &["emulator isn't installed", "SDK Manager"]);
    let with_command = Facts { android_command: true, ..found(sdk.path()) };
    says(&with_command, &["`android sdk install emulator`"]);
    for (version, old) in [("36.4.9", true), ("37.2.11", true), ("37.2.12", false), ("37.10.1", false), ("38.0.0", false)] {
        pretend::emulator(sdk.path(), version, "");
        let facts = found(sdk.path());
        assert_eq!(facts.support().why.unwrap().contains(&format!("37.2.12 of the emulator or later, and this is {version}")), old);
    }
    says(&found(sdk.path()), &["Platform-Tools aren't installed", "Install them"]);
    pretend::write(&sdk.path().join("platform-tools/adb"), "");
    says(&found(sdk.path()), &["no system image"]);
    // One for another processor, a watch's, and one too old aren't for this.
    pretend::image(sdk.path(), "system-images/android-37.0/google_apis/x86_64", "37", "17");
    pretend::image(sdk.path(), "system-images/android-36/android-wear/arm64-v8a", "36", "16");
    pretend::image(sdk.path(), "system-images/android-29/google_apis/arm64-v8a", "29", "10");
    says(&found(sdk.path()), &["no system image", "Android 11 or later"]);
    pretend::image(sdk.path(), pretend::IMAGE, "37.0", "17");
    assert_eq!(found(sdk.path()).support().level, SupportLevel::Live);
}

#[test]
fn only_a_mac_with_apple_silicon_runs_them() {
    let sdk = tempfile::tempdir().unwrap();
    pretend::install(sdk.path());
    let intel = Facts { apple_silicon: false, ..found(sdk.path()) }.support();
    assert!(intel.level == SupportLevel::None && intel.why.unwrap().contains("Apple Silicon"));
    let linux = Facts { mac: false, apple_silicon: false, ..found(sdk.path()) }.support();
    assert!(linux.level == SupportLevel::None && linux.why.unwrap().contains("aren't supported on this system yet"));
}

#[test]
fn a_model_is_offered_once_for_each_android_on_its_best_image() {
    let sdk = tempfile::tempdir().unwrap();
    pretend::install(sdk.path());
    pretend::image(sdk.path(), "system-images/android-37.0/google_apis/arm64-v8a", "37.0", "17");
    pretend::image(sdk.path(), "system-images/android-35/default/arm64-v8a", "35", "15");
    let models = found(sdk.path()).models();
    let phones: Vec<_> = models.iter().filter(|m| m.name == "Medium Phone").map(|m| (m.os.as_str(), m.runtime.as_str())).collect();
    assert_eq!(phones, [("Android 17", pretend::IMAGE), ("Android 15", "system-images/android-35/default/arm64-v8a")]);
    assert_eq!(models.len(), 2 * MODELS.len());
    for model in &models {
        assert!(Shape::parse(&model.model).is_some(), "{model:?}");
    }
}

#[test]
fn the_sdk_is_found_by_the_environment_the_home_folder_or_the_path() {
    let dir = tempfile::tempdir().unwrap();
    // `/tmp` is a link on a Mac, and one found on the PATH is followed.
    let dir = dir.path().canonicalize().unwrap();
    let in_home = dir.join(if cfg!(target_os = "macos") { "home/Library/Android/sdk" } else { "home/Android/Sdk" });
    for sdk in [dir.join("named"), in_home.clone(), dir.join("elsewhere")] {
        pretend::emulator(&sdk, "37.3.10", "");
    }
    std::fs::create_dir(dir.join("bin")).unwrap();
    std::os::unix::fs::symlink(dir.join("elsewhere/emulator/emulator"), dir.join("bin/emulator")).unwrap();
    let find = |vars: &[(&str, &str)]| {
        let vars: Vec<(String, PathBuf)> = vars.iter().map(|(k, v)| (k.to_string(), dir.join(v))).collect();
        super::find(&move |key| vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())).map(|sdk| sdk.root)
    };
    assert_eq!(find(&[("ANDROID_HOME", "named"), ("HOME", "home")]), Some(dir.join("named")));
    assert_eq!(find(&[("ANDROID_HOME", "gone"), ("HOME", "home")]), Some(in_home));
    assert_eq!(find(&[("HOME", "nobody"), ("PATH", "bin")]), Some(dir.join("elsewhere")));
    assert_eq!(find(&[("HOME", "nobody")]), None);
}

#[test]
fn a_screen_reads_back_as_it_was_written_and_upright() {
    let phone = Shape { width: 1080, height: 2400, density: 420 };
    assert_eq!(Shape::parse(&phone.to_string()), Some(phone));
    assert_eq!(Shape::parse("2560x1600@320"), Some(Shape { width: 1600, height: 2560, density: 320 }));
    for bad in ["", "1080x2400", "0x0@0", "1080x2400@-1", "99999x1@160", "a phone"] {
        assert_eq!(Shape::parse(bad), None, "{bad}");
    }
}
