use super::*;
use octryx_client::board::{self, Request};
#[tauri::command]
pub(super) fn board_projects<R: tauri::Runtime>(
    window: tauri::Window<R>,
) -> Result<Vec<(PathBuf, String)>, String> {
    let dir = actions::operator(&window).map_err(|_| "operação restrita")?;
    board::projects(&dir).map_err(|_| "Não foi possível consultar os projetos".into())
}
#[tauri::command]
pub(super) async fn board_action<R: tauri::Runtime>(
    window: tauri::Window<R>,
    folder: PathBuf,
    request: Request,
) -> Result<serde_json::Value, String> {
    let dir = actions::operator(&window).map_err(|_| "operação restrita")?;
    validate_project(&dir, &folder).await?;
    tauri::async_runtime::spawn_blocking(move || {
        board::run(&folder, &dir, request).map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "falha ao executar a operação".to_string())?
}

/// Com o registro de vínculos ilegível, a pasta vinculada some da lista. Mostra a causa.
fn unknown_reason(dir: &Path, fallback: &str) -> String {
    octryx_core::project::ProjectRegistry::load(dir)
        .err()
        .map_or(fallback.to_string(), |err| {
            format!("não foi possível conferir o vínculo do projeto: {err}")
        })
}

async fn validate_project(dir: &Path, folder: &Path) -> Result<(), String> {
    let known = board::projects(dir)
        .map_err(|_| "base indisponível")?
        .iter()
        .any(|(p, _)| p == folder);
    if !known {
        let mut client = connect(dir)
            .await
            .map_err(|_| unknown_reason(dir, "abra o projeto na CLI com octryx board listar"))?;
        let runs = timeout(LIMIT, list_runs(&mut client))
            .await
            .map_err(|_| "tempo excedido")?
            .map_err(|_| "projeto indisponível")?;
        if !runs.iter().any(|r| r.workdir == folder) {
            return Err(unknown_reason(dir, "projeto desconhecido"));
        }
    }
    if folder.canonicalize().ok().as_deref() != Some(folder) {
        return Err("pasta alterada".into());
    }
    Ok(())
}
#[tauri::command]
pub(super) async fn prerequisites<R: tauri::Runtime>(
    window: tauri::Window<R>,
    folder: PathBuf,
) -> Result<Vec<octryx_client::readiness::Check>, String> {
    let dir = actions::operator(&window).map_err(|_| "operação restrita")?;
    validate_project(&dir, &folder).await?;
    tauri::async_runtime::spawn_blocking(move || octryx_client::readiness::implementation(&folder))
        .await
        .map_err(|_| "Falha na leitura do projeto".into())
}

#[tauri::command]
pub(super) async fn board_handoff<R: tauri::Runtime>(
    window: tauri::Window<R>,
    input: board::Handoff,
) -> Result<serde_json::Value, String> {
    let dir = actions::operator(&window).map_err(|_| "operação restrita")?;
    let mut client = connect(&dir).await.map_err(|_| "daemon indisponível")?;
    let runs = timeout(LIMIT, list_runs(&mut client))
        .await
        .map_err(|_| "tempo excedido")?
        .map_err(|_| "execuções indisponíveis")?;
    let root = runs
        .iter()
        .find(|r| r.run_id.as_str() == input.run && r.status == RunStatus::Active)
        .ok_or("execução inativa")?
        .workdir
        .canonicalize()
        .map_err(|_| "projeto indisponível")?;
    timeout(
        std::time::Duration::from_secs(20),
        board::handoff(&root, &dir, input),
    )
    .await
    .map_err(|_| "Resposta incerta. Confira a equipe antes de tentar novamente.")?
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub(super) async fn delivery<R: tauri::Runtime>(
    window: tauri::Window<R>,
    run: String,
    delivery_id: Option<String>,
) -> Result<serde_json::Value, String> {
    let dir = actions::operator(&window).map_err(|_| "operação restrita")?;
    let mut client = connect(&dir).await.map_err(|_| "daemon indisponível")?;
    let plan = timeout(
        LIMIT,
        octryx_client::delivery_plan(&mut client, &run, delivery_id.as_deref()),
    )
    .await
    .map_err(|_| "tempo excedido")?
    .map_err(|_| "Não foi possível carregar a entrega")?;
    // Sem resposta do Git, a tela mostra o plano e diz que a integração não foi verificada.
    let marked = timeout(LIMIT, evidence::mark_integrated(&mut client, plan.clone())).await;
    Ok(marked.ok().flatten().unwrap_or(plan))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_folder_reports_an_unreadable_link_registry() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            unknown_reason(tmp.path(), "projeto desconhecido"),
            "projeto desconhecido"
        );
        std::fs::write(tmp.path().join("projects.json"), "{quebrado").unwrap();
        let erro = unknown_reason(tmp.path(), "projeto desconhecido");
        assert!(erro.contains("conferir o vínculo"), "{erro}");
        assert!(erro.contains("projects.json"), "{erro}");
    }
}
