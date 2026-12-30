//! Generates the clients of `idb_companion` and of the Android emulator, from
//! their makers' own definitions.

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
    Ok(())
}
