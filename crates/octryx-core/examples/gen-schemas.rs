//! Gera os arquivos `schemas/*.schema.json` a partir dos tipos de `octryx-core`.

use std::fs;
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let schemas_dir = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or("não foi possível localizar a raiz do workspace")?
        .join("schemas");

    fs::create_dir_all(&schemas_dir)?;

    for (filename, content) in octryx_core::schemas::generate_all()? {
        let dest = schemas_dir.join(filename);
        fs::write(&dest, content)?;
        println!("gerado {}", dest.display());
    }

    Ok(())
}
