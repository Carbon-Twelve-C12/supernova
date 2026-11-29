use vergen::EmitBuilder;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Generate build information without panicking (ADR-0009 compliant)
    EmitBuilder::builder()
        .build_timestamp()
        .git_sha(true)
        .rustc_semver()
        .emit()?;
    Ok(())
}
