//! A WebView escolhe o ID de uma execução. O caminho vem do daemon.
use super::*;
use octryx_client::settings::{read_existing, save};
use octryx_core::OctryxConfig;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use toml_edit::{DocumentMut, Item, Table, value};

#[derive(Deserialize, Copy, Clone)]
#[serde(rename_all = "snake_case")]
pub(super) enum Field {
    Workers,
    Minutes,
}
#[derive(Deserialize)]
pub(super) struct Change {
    field: Field,
    value: u32,
    revision: String,
}
#[derive(Serialize, Debug)]
pub(super) struct View {
    readiness: Option<Vec<octryx_client::readiness::Check>>,
    path: PathBuf,
    revision: String,
    workers: u32,
    minutes: u32,
    workers_source: String,
    minutes_source: String,
}

fn edit(home: &Path, project: Option<&Path>, change: Option<Change>) -> Result<View, Failure> {
    let global = OctryxConfig::global_path(home);
    let local = project.map(|p| p.join("octryx.toml"));
    let path = local.as_ref().unwrap_or(&global);
    let global_text = read_existing(&global).map_err(|_| Failure::Configuration)?;
    let local_text = local
        .as_ref()
        .map(|p| read_existing(p))
        .transpose()
        .map_err(|_| Failure::Configuration)?
        .flatten();
    let fingerprint = |g: &Option<String>, p: &Option<String>| {
        use std::fmt::Write;
        let mut revision = String::new();
        for byte in Sha256::digest(serde_json::to_vec(&(path, g, p)).expect("caminho UTF-8")) {
            write!(revision, "{byte:02x}").unwrap();
        }
        revision
    };
    let mut revision = fingerprint(&global_text, &local_text);
    let old = if local.is_some() {
        &local_text
    } else {
        &global_text
    };
    let updated = if let Some(change) = change {
        if revision != change.revision {
            return Err(Failure::Changed);
        }
        if change.value == 0 {
            return Err(Failure::Configuration);
        }
        let (table, key) = match change.field {
            Field::Workers => ("run", "max_concurrent"),
            Field::Minutes => ("guardrails", "max_minutes"),
        };
        let mut doc = old
            .as_deref()
            .unwrap_or("")
            .parse::<DocumentMut>()
            .map_err(|_| Failure::Configuration)?;
        doc.entry(table)
            .or_insert(Item::Table(Table::new()))
            .as_table_like_mut()
            .ok_or(Failure::Configuration)?
            .insert(key, value(i64::from(change.value)));
        Some(doc.to_string())
    } else {
        None
    };
    let (g, p) = if local.is_some() {
        (&global_text, updated.as_ref().or(local_text.as_ref()))
    } else {
        (
            if updated.is_some() {
                &updated
            } else {
                &global_text
            },
            None,
        )
    };
    let (cfg, source) = OctryxConfig::preview(
        project.unwrap_or(home),
        home,
        Some(g.as_deref().unwrap_or("")),
        Some(p.map_or("", String::as_str)),
    )
    .map_err(|_| Failure::Configuration)?;
    if let Some(raw) = updated.as_deref() {
        if local.is_some()
            && read_existing(&global).map_err(|_| Failure::Configuration)? != global_text
        {
            return Err(Failure::Changed);
        }
        save(path, old.as_deref(), raw).map_err(|_| Failure::Forbidden)?;
        revision = if local.is_some() {
            fingerprint(&global_text, &updated)
        } else {
            fingerprint(&updated, &None)
        };
    }
    Ok(View {
        readiness: project.map(octryx_client::readiness::implementation),
        path: path.clone(),
        revision,
        workers: cfg.run.max_concurrent,
        minutes: cfg.guardrails.max_minutes,
        workers_source: source["run.max_concurrent"].clone(),
        minutes_source: source["guardrails.max_minutes"].clone(),
    })
}

#[tauri::command]
pub(super) async fn settings<R: tauri::Runtime>(
    window: tauri::Window<R>,
    run_id: Option<String>,
    change: Option<Change>,
) -> Result<View, Failure> {
    let dir = actions::operator(&window)?;
    let home = std::env::home_dir()
        .filter(|p| p.is_absolute() && p.to_str().is_some())
        .ok_or(Failure::Directory)?;
    let path = if let Some(id) = run_id {
        let mut client = connect(&dir).await?;
        let run = timeout(LIMIT, list_runs(&mut client))
            .await
            .map_err(|_| Failure::Timeout)?
            .map_err(|_| Failure::Protocol)?
            .into_iter()
            .find(|r| r.run_id.as_str() == id)
            .ok_or(Failure::Changed)?;
        if !run.workdir.is_absolute()
            || !run.workdir.is_dir()
            || run.workdir.to_str().is_none()
            || run.workdir.is_symlink()
        {
            return Err(Failure::Directory);
        }
        Some(run.workdir)
    } else {
        None
    };
    static WRITER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = WRITER.lock().await;
    edit(&home, path.as_deref(), change)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overlays_follow_cli_and_reject_conflicts() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let global = |change| edit(home.path(), None, change);
        let project = |change| edit(home.path(), Some(repo.path()), change);
        let v = global(None).unwrap();
        let updated = global(Some(Change {
            field: Field::Workers,
            value: 4,
            revision: v.revision.clone(),
        }))
        .unwrap();
        assert_eq!(updated.workers_source, "global");
        assert!(matches!(
            global(Some(Change {
                field: Field::Workers,
                value: 6,
                revision: v.revision
            })),
            Err(Failure::Changed)
        ));
        let v = project(None).unwrap();
        assert_eq!(v.workers, 4);
        assert!(
            project(Some(Change {
                field: Field::Minutes,
                value: 0,
                revision: v.revision.clone()
            }))
            .is_err()
        );
        assert!(!v.path.exists());
        let updated = project(Some(Change {
            field: Field::Minutes,
            value: 27,
            revision: v.revision,
        }))
        .unwrap();
        assert_eq!(updated.minutes_source, "project");
        let cfg = OctryxConfig::load_project_in(repo.path(), home.path()).unwrap();
        assert_eq!(
            (cfg.run.max_concurrent, cfg.guardrails.max_minutes),
            (4, 27)
        );
    }
}
