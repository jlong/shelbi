//! Generates the `idb_companion` client from Meta's own definition.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=proto/idb.proto");
    let files = protox::compile(["idb.proto"], ["proto"])?;
    tonic_prost_build::configure()
        // The server half is for the pretend companion the tests run.
        .build_server(true)
        // idb has a call named `connect`, which clashes with the helper of that
        // name tonic would write.
        .build_transport(false)
        .compile_fds(files)?;
    Ok(())
}
