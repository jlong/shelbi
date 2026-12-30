//! An Android SDK with nothing in it but what is looked at: its versions, its
//! system images, and an `emulator` and an `adb` that are scripts.

use std::path::Path;

pub const IMAGE: &str = "system-images/android-37.0/google_apis_playstore/arm64-v8a";

/// An SDK at `root` with everything there is to need.
pub fn install(root: &Path) {
    emulator(root, "37.3.10", EMULATOR);
    script(&root.join("platform-tools/adb"), ADB);
    image(root, IMAGE, "37.0", "17");
}

/// The emulator, at `version`.
pub fn emulator(root: &Path, version: &str, body: &str) {
    script(&root.join("emulator/emulator"), body);
    write(&root.join("emulator/source.properties"), &format!("Pkg.Revision={version}\nPkg.Path=emulator\n"));
}

/// A system image in the folder `path`.
pub fn image(root: &Path, path: &str, api: &str, release: &str) {
    write(&root.join(path).join("source.properties"), &format!("AndroidVersion.ApiLevel={api}\n"));
    write(&root.join(path).join("build.prop"), &format!("# Android\nro.build.version.release_or_codename={release}\n"));
}

/// A device's two files in `dir`, as Android Studio writes them.
pub fn device(dir: &Path, file: &str, name: &str, image: &str) {
    let folder = dir.join(format!("{file}.avd"));
    write(&dir.join(format!("{file}.ini")), &format!("path={}\ntarget=android-37.0\n", folder.display()));
    let screen = "hw.lcd.width=1080\nhw.lcd.height=2400\nhw.lcd.density=420\n";
    write(&folder.join("config.ini"), &format!("avd.ini.displayname={name}\n{screen}image.sysdir.1={image}/\n"));
}

pub fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    // Under another name first: a test that starts something at this moment would
    // have the file open for writing, and a program that is can't be run.
    let new = path.with_extension("new");
    write(&new, &format!("#!/bin/sh\n{body}"));
    std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(new, path).unwrap();
}

/// Says where its interface is and goes on until it is ended. It writes down what
/// it was started with.
pub const EMULATOR: &str = r#"
echo "$@" > "$ANDROID_HOME/emulator.args"
env > "$ANDROID_HOME/emulator.env"
case "$(uname)" in
    Darwin) running="$HOME/Library/Caches/TemporaryItems/avd/running" ;;
    *) running="$HOME/.android/avd/running" ;;
esac
mkdir -p "$running"
echo "grpc.token=sesame" > "$running/pid_$$.ini"
while :; do sleep 0.1; done
"#;

/// Writes down what it is asked, and answers what the tests need.
const ADB: &str = r#"
echo "$@" >> "$ANDROID_HOME/adb.log"
case "$*" in
    *getprop*) echo 1 ;;
    *resolve-activity*com.example.pad*) echo "priority=0"; echo "com.example.pad/.Main" ;;
    *resolve-activity*) echo "No activity found" ;;
    *"packages -U com.example.pad"*) echo "package:com.example.pad.more uid:10200"; echo "package:com.example.pad uid:10190" ;;
    *pidof*) echo "4242 4243" ;;
    *"am start"*wrong*) echo "Error: Activity not started, unknown error" ;;
    *"date +%s"*) echo 2000 ;;
    *logcat*) echo "I/Pad: one"; echo "I/Pad: two" ;;
    *install*broken.apk*) echo "adb: failed to install broken.apk: Failure [INSTALL_FAILED_OLDER_SDK: needs 40]" >&2; exit 1 ;;
esac
"#;
