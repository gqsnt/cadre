#[tokio::test]
async fn model_schema_matches_migrations() -> cadre::Result<()> {
    cadre::verify_schema_matches_migrations(&borrow::PRIMARY_SCHEMA, &Default::default(), true)
        .await
}

#[test]
fn all_migration_files_are_embedded() -> cadre::Result<()> {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("Cargo manifest directory");
    let dir = std::path::Path::new(&manifest_dir).join("migrations");
    let files = borrow::PRIMARY_SCHEMA.migrations();
    assert_eq!(dir.read_dir()?.count(), files.migrations().len());
    for file in files.migrations() {
        let path = dir.join(format!("{:04}_{}.sql", file.id(), file.name()));
        assert_eq!(std::fs::read_to_string(path)?, file.sql());
    }
    Ok(())
}
