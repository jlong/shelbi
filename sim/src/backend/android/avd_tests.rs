use super::*;
use crate::backend::android::pretend_sdk as pretend;

struct Place {
    dir: tempfile::TempDir,
    sdk: Sdk,
    own: Own,
}

fn place() -> Place {
    let dir = tempfile::tempdir().unwrap();
    let (sdk, own) = (Sdk { root: dir.path().join("sdk") }, Own { root: dir.path().join("own") });
    pretend::install(&sdk.root);
    Place { dir, sdk, own }
}

impl Place {
    fn users(&self) -> Vec<ListedDevice> {
        let dir = self.dir.path().join("users");
        users(&self.sdk, &move |key| (key == "ANDROID_AVD_HOME").then(|| dir.clone()))
    }
}

fn phone() -> SimDevice {
    SimDevice {
        udid: String::new(),
        name: "Medium Phone".into(),
        model: "1080x2400@420".into(),
        runtime: pretend::IMAGE.into(),
        os: "Android 17".into(),
    }
}

/// Every file under `dir` and what is in it.
fn all(dir: &Path) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    for name in names(dir) {
        let path = dir.join(name);
        if path.is_dir() {
            found.extend(all(&path));
        } else {
            found.push((path.clone(), std::fs::read_to_string(&path).unwrap()));
        }
    }
    found
}

#[test]
fn a_device_is_made_found_by_its_name_and_deleted() {
    let Place { sdk, own, .. } = &place();
    let name = "Medium Phone (Shelbi s3 k3f9qa)";
    let udid = own.make(sdk, &phone(), name).unwrap();
    assert_eq!(udid, "Medium_Phone_Shelbi_s3_k3f9qa");
    assert_eq!(own.devices(sdk), [SimDevice { udid: udid.clone(), name: name.into(), ..phone() }]);
    let config = properties(&own.folder(&udid).unwrap().join("config.ini"));
    for (key, says) in [("hw.keyboard", "yes"), ("hw.ramSize", "4096"), ("PlayStore.enabled", "true"), ("hw.lcd.density", "420")] {
        assert_eq!(value(&config, key), Some(says));
    }
    assert!(own.make(sdk, &phone(), name).is_err(), "one of that name is there");

    pretend::write(&own.folder(&udid).unwrap().join("tmp/disk.img"), "");
    own.delete(&udid).unwrap();
    assert!(own.devices(sdk).is_empty() && names(&own.avds()).is_empty());
}

#[test]
fn one_whose_making_was_cut_short_isnt_there_and_is_made_again() {
    let Place { sdk, own, .. } = &place();
    pretend::write(&own.avds().join("Medium_Phone_Shelbi_s1_x.avd/half"), "");
    assert!(own.devices(sdk).is_empty());
    let udid = own.make(sdk, &phone(), "Medium Phone (Shelbi s1 x)").unwrap();
    assert!(!own.folder(&udid).unwrap().join("half").exists());
}

#[test]
fn a_device_of_the_users_is_listed_and_never_changed() {
    let place = place();
    let dir = place.dir.path().join("users");
    pretend::device(&dir, "Medium_Phone_API_37.0", "Medium Phone API 37.0", pretend::IMAGE);
    pretend::device(&dir, "Watch", "Watch", "system-images/android-36/android-wear/arm64-v8a");
    pretend::device(&dir, "Old", "Old", "system-images/android-37.0/google_apis_playstore/x86_64");
    pretend::write(&dir.join("Broken.ini"), "path=/no/such\n");
    let before = all(&dir);

    let listed = place.users();
    assert_eq!(listed.len(), 1, "only what could run here: {listed:?}");
    let device = &listed[0];
    assert!(device.copy_only && !device.in_use);
    assert_eq!(device.device.name, "Medium Phone API 37.0");
    // It isn't one of those that may be started, stopped or deleted, by any name.
    let Place { sdk, own, .. } = &place;
    own.make_dirs().unwrap();
    assert!(own.devices(sdk).is_empty());
    let folder = dir.join("Medium_Phone_API_37.0");
    let up_there = format!("../../users/{}", "Watch");
    for id in [device.device.udid.as_str(), "Medium_Phone_API_37.0", folder.to_str().unwrap(), &up_there, "", "-x"] {
        assert!(own.folder(id).is_err() && own.delete(id).is_err() && own.shape(id).is_err(), "{id}");
    }
    // A copy is of its screen and system.
    let copy = own.make(sdk, &device.device, "Medium Phone (Shelbi s1 a)").unwrap();
    assert_eq!(own.shape(&copy).unwrap(), Shape { width: 1080, height: 2400, density: 420 });
    own.delete(&copy).unwrap();
    assert_eq!(all(&dir), before);
}

#[test]
fn a_device_the_user_has_open_is_in_use() {
    let place = place();
    let dir = place.dir.path().join("users");
    pretend::device(&dir, "Mine", "Mine", pretend::IMAGE);
    let lock = dir.join("Mine.avd/hardware-qemu.ini.lock");
    // As the emulator writes it: its number, and a zero.
    pretend::write(&lock, &format!("{}\0", std::process::id()));
    assert!(place.users()[0].in_use);
    // One that was killed leaves it behind.
    pretend::write(&lock, "999999999\0");
    assert!(!place.users()[0].in_use);
}

#[test]
fn a_device_isnt_made_of_what_isnt_there() {
    let Place { sdk, own, .. } = &place();
    let gone = SimDevice { runtime: "system-images/android-40/google_apis/arm64-v8a".into(), os: "Android 20".into(), ..phone() };
    let e = own.make(sdk, &gone, "x").unwrap_err();
    assert!(e.to_string().contains("Android 20 isn't installed"), "{e}");
    assert!(own.make(sdk, &SimDevice { model: "iPhone".into(), ..phone() }, "x").is_err());
    assert!(names(&own.avds()).is_empty());
}
