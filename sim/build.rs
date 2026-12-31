//! Two jobs: generate the clients of `idb_companion` and of the Android emulator
//! from their makers' own definitions, and the license texts `shelbi-sim
//! licenses` prints ([`licenses`]).

#[path = "../crates/shelbi-app/build_support/licenses.rs"]
mod licenses;

/// Every crate goes in the one list: nothing is shown on its own, as the apps'
/// Acknowledgements do.
const LICENSES: licenses::Config = licenses::Config {
    root: None,
    subject: "shelbi-sim",
    long_tail_skip: &[],
    featured_files: &[],
    rerun_if_changed: &["Cargo.lock", "Cargo.toml", "../crates/shelbi-app/build_support/licenses.rs"],
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The server halves are for the pretend ones the tests run. The emulator's
    // has a hundred calls, and a pretend one answers a few.
    for (proto, stubs) in [("idb.proto", false), ("emulator_controller.proto", true)] {
        println!("cargo:rerun-if-changed=proto/{proto}");
        let files = protox::compile([proto], ["proto"])?;
        tonic_prost_build::configure()
            .build_server(true)
            .generate_default_stubs(stubs)
            // idb has a call named `connect`, which clashes with the helper of
            // that name tonic would write.
            .build_transport(false)
            .compile_fds(files)?;
    }
    licenses::generate(&LICENSES);
    Ok(())
}
