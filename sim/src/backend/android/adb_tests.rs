use super::*;
use crate::backend::android::pretend_sdk as pretend;

struct Place {
    dir: tempfile::TempDir,
    adb: Adb,
}

fn place() -> Place {
    let dir = tempfile::tempdir().unwrap();
    let (sdk, own) = (Sdk { root: dir.path().join("sdk") }, Own { root: dir.path().join("own") });
    pretend::install(&sdk.root);
    own.make_dirs().unwrap();
    Place { adb: Adb::new(&own, &sdk, "emulator-5600".into()), dir }
}

impl Place {
    /// What `adb` was asked, without how it is told which one and which device.
    fn asked(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.dir.path().join("sdk/adb.log")).unwrap_or_default();
        let to_this = format!("-P {} -s emulator-5600 ", self.adb.port());
        log.lines().map(|l| l.strip_prefix(&to_this).unwrap_or_else(|| panic!("{l}")).to_string()).collect()
    }
}

#[test]
fn words_reach_the_devices_shell_as_they_are() {
    assert_eq!(quoted(&["am", "start", "-n", "com.example/.Main"]), "am start -n com.example/.Main");
    assert_eq!(quoted(&["a b", "", "it's", "$HOME;rm", "*"]), r"'a b' '' 'it'\''s' '$HOME;rm' '*'");
}

#[tokio::test]
async fn an_app_is_opened_by_its_id_and_passed_what_was_asked() {
    let place = place();
    let args = ["--es".to_string(), "name".into(), "a value".into()];
    assert_eq!(place.adb.launch("com.example.pad", &args).await.unwrap(), Some(4242));
    let asked = place.asked();
    assert!(asked.contains(&"shell am start -S -W -n com.example.pad/.Main --es name 'a value'".to_string()), "{asked:?}");
    for (id, says) in [("com.example.none", "isn't installed"), ("x;reboot", "isn't an app's id"), ("", "isn't an app's id")] {
        let e = place.adb.launch(id, &[]).await.unwrap_err().to_string();
        assert!(e.contains(says), "{e}");
    }
    let e = place.adb.launch("com.example.pad", &["wrong".into()]).await.unwrap_err().to_string();
    assert!(e.contains("Activity not started"), "{e}");
    assert!(!place.asked().iter().any(|l| l.contains("reboot")));
}

#[tokio::test]
async fn an_app_that_cant_be_installed_says_why() {
    let place = place();
    let file = |name: &str| {
        let path = place.dir.path().join(name);
        std::fs::write(&path, "").unwrap();
        path
    };
    for (app, says) in [
        (file("Pad.app"), "isn't an Android app"),
        (file("pad.aab"), "build an APK"),
        (place.dir.path().join("no.apk"), "there is no app"),
        (file("broken.apk"), "the device refused the app: INSTALL_FAILED_OLDER_SDK: needs 40"),
    ] {
        let e = place.adb.install(&app).await.unwrap_err().to_string();
        assert!(e.contains(says), "{e}");
    }
    // One whose id can't be read is installed all the same.
    assert_eq!(place.adb.install(&file("odd name.apk")).await.unwrap(), None);
    assert!(place.asked().last().unwrap().ends_with("odd name.apk"));
}

#[tokio::test]
async fn the_log_is_an_apps_own_from_when_was_asked() {
    let place = place();
    let ask = LogAsk { app: Some("com.example.pad".into()), follow: false, last: Duration::from_secs(300) };
    let out = place.adb.logs(&ask).await.unwrap().output().await.unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "I/Pad: one\nI/Pad: two\n");
    assert_eq!(place.asked().last().unwrap(), "logcat -v time -d -T 1700.000 --uid=10190");
    let follow = LogAsk { follow: true, ..Default::default() };
    place.adb.logs(&follow).await.unwrap().output().await.unwrap();
    assert_eq!(place.asked().last().unwrap(), "logcat -v time -T 1");
    let none = LogAsk { app: Some("com.example.none".into()), ..Default::default() };
    assert!(place.adb.logs(&none).await.unwrap_err().to_string().contains("isn't installed"));
}

#[tokio::test]
async fn settings_are_androids_own() {
    let place = place();
    for ui in [Ui::Appearance { dark: true }, Ui::TextSize(shelbi_proto::sim::SimTextSize::ExtraLarge)] {
        place.adb.set_ui(ui).await.unwrap();
    }
    assert_eq!(place.asked(), ["shell cmd uimode night yes", "shell settings put system font_scale 1.15"]);
}
