use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);
    let proto_path = manifest_dir.join("../../api.proto").canonicalize()?;

    println!("cargo:rerun-if-changed={}", proto_path.display());

    tonic_build::configure()
        .build_client(true)
        .build_server(true)
        .compile_protos(&[&proto_path], &[proto_path.parent().unwrap()])?;

    println!("✅ gRPC code generated from api.proto");
    Ok(())
}
