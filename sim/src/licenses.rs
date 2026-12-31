//! The licenses of what `shelbi-sim` is built from. They are in the program, so
//! every way it is installed carries them; `shelbi-sim licenses` prints them.

/// What the build script wrote: the crates `shelbi-sim` links and their notices.
#[allow(dead_code, clippy::match_single_binding)]
mod generated {
    pub struct Crate {
        pub name: &'static str,
        pub version: &'static str,
        pub license: &'static str,
    }

    include!(concat!(env!("OUT_DIR"), "/licenses.rs"));
}

/// The license of `proto/idb.proto`, which the client of `idb_companion` is
/// generated from.
const IDB: &str = include_str!("../proto/LICENSE");

/// The license of `proto/emulator_controller.proto`, which the client of the
/// Android emulator is generated from. The file's own first lines have the
/// copyright, which this text leaves out.
const EMULATOR: &str = include_str!("../proto/LICENSE-APACHE");

/// Every license, as `shelbi-sim licenses` prints them.
pub fn text() -> String {
    format!(
        "shelbi-sim is part of Shelbi, which is under the MIT License: https://github.com/jlong/shelbi\n\n\
         It talks to idb_companion as idb's own protocol file says \
         (https://github.com/facebook/idb), which is under this license:\n\n{}\n\n\
         It talks to the Android emulator as the protocol file that comes with it says \
         (emulator_controller.proto), Copyright (C) 2018 The Android Open Source Project, \
         which is under this license:\n\n{}\n\n{}\n",
        IDB.trim_end(),
        EMULATOR.trim_end(),
        generated::CRATE_NOTICES.trim_end(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_protocol_files_are_covered() {
        let text = text();
        let protocols = text.split_once("compiled into shelbi-sim. ").expect("the crates").0;
        assert!(protocols.contains(IDB.trim_end()) && IDB.contains("Copyright (c) Meta Platforms, Inc. and affiliates."));
        assert!(protocols.contains(EMULATOR.trim_end()) && EMULATOR.contains("Apache License"));
        // The copyright is the file's own, so a newer copy with another one shows.
        let first = include_str!("../proto/emulator_controller.proto").lines().next().unwrap();
        assert!(protocols.contains(first.trim_start_matches("// ")), "{first}");
        // A third file in `proto/` needs its license here too.
        let mut protos: Vec<_> = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/proto"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with(".proto"))
            .collect();
        protos.sort();
        assert_eq!(protos, ["emulator_controller.proto", "idb.proto"]);
    }

    #[test]
    fn every_crate_is_covered() {
        let text = text();
        assert!(text.contains("compiled into shelbi-sim. "), "every crate is in the one list");
        for krate in ["tonic", "tokio", "prost", "hyper-util"] {
            let c = generated::CRATES.iter().find(|c| c.name == krate).unwrap_or_else(|| panic!("no {krate}"));
            assert!(text.contains(&format!("{} {} · {}", c.name, c.version, c.license)), "{krate} isn't listed");
        }
        assert!(!generated::CRATES.iter().any(|c| c.name == "tempfile" || c.name == "protox"), "only what ships");
        // A crate with no notice would be in the list and under no text.
        let notices = text.split_once("\nNOTICES").expect("notices").1;
        for c in generated::CRATES {
            assert!(notices.contains(&format!("{} {}", c.name, c.version)), "{} has no notice", c.name);
        }
    }
}
