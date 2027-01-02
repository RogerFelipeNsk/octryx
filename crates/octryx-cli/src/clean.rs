//! Subcomando `octryx clean` para inspecionar e remover worktrees gerenciados antigos.

use std::io::{self, Write};

use anyhow::Result;
use octryx_core::api::{
    CleanApplyParams, CleanApplyResult, CleanListResult, CleanWorktreeEntry, METHOD_CLEAN_APPLY,
    METHOD_CLEAN_LIST, RunStatus,
};

use crate::client::ControlClient;
use crate::doctor::format_bytes;

pub async fn run(
    client: &mut ControlClient,
    dry_run: bool,
    apply: bool,
    yes: bool,
    json: bool,
) -> Result<()> {
    let raw = client
        .call(METHOD_CLEAN_LIST, serde_json::json!({}))
        .await?;
    let list: CleanListResult = serde_json::from_value(raw)?;

    if dry_run || !apply {
        if json {
            println!("{}", serde_json::to_string_pretty(&list)?);
        } else {
            print!("{}", format_list(&list, true));
        }
        return Ok(());
    }

    if !json {
        print!("{}", format_list(&list, false));
    } else if !yes {
        eprint!("{}", format_list(&list, false));
    }

    let candidates: Vec<String> = list
        .entries
        .iter()
        .filter(|e| e.removable)
        .map(|e| e.name.clone())
        .collect();

    if candidates.is_empty() {
        if json {
            let empty = CleanApplyResult {
                removed: Vec::new(),
                kept: list.entries,
                freed_bytes: 0,
                warnings: list.warnings,
            };
            println!("{}", serde_json::to_string_pretty(&empty)?);
        } else {
            println!("nenhum worktree liberado para remoção");
        }
        return Ok(());
    }

    if !yes {
        eprint!(
            "Remover {} worktree(s) liberado(s) ({})? [s/N] ",
            candidates.len(),
            format_bytes(list.removable_bytes)
        );
        io::stderr().flush()?;
        let mut resposta = String::new();
        io::stdin().read_line(&mut resposta)?;
        if !resposta.trim().eq_ignore_ascii_case("s") {
            if !json {
                println!("operação cancelada");
            }
            return Ok(());
        }
    }

    let params = CleanApplyParams {
        candidates: Some(candidates),
    };
    let raw_apply = client
        .call(METHOD_CLEAN_APPLY, serde_json::to_value(&params)?)
        .await?;
    let result: CleanApplyResult = serde_json::from_value(raw_apply)?;

    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        print!("{}", format_apply(&result));
    }

    Ok(())
}

fn run_status_label(status: Option<RunStatus>) -> &'static str {
    match status {
        Some(RunStatus::Active) => "ativa",
        Some(RunStatus::Pausing) => "pausando",
        Some(RunStatus::Paused) => "pausada",
        Some(RunStatus::Resuming) => "retomando",
        Some(RunStatus::Ending) => "encerrando",
        Some(RunStatus::Ended) => "encerrada",
        None => "-",
    }
}

fn format_entry(entry: &CleanWorktreeEntry) -> String {
    let repo = entry
        .repo
        .as_ref()
        .map_or_else(|| "-".to_string(), |p| p.display().to_string());
    let branch = entry.branch.as_deref().unwrap_or("-");
    let session = match (&entry.session_id, entry.session_active) {
        (Some(sid), true) => format!("{sid} (ativa)"),
        (Some(sid), false) => format!("{sid} (encerrada)"),
        (None, _) => "-".to_string(),
    };
    let run = match (&entry.run_id, entry.run_status) {
        (Some(rid), st) => format!("{rid} ({})", run_status_label(st)),
        (None, _) => "-".to_string(),
    };
    let task = entry.task_id.as_ref().map_or_else(
        || "-".to_string(),
        |id| {
            format!(
                "{id} ({})",
                entry.task_status.as_deref().unwrap_or("desconhecida")
            )
        },
    );
    let status = if entry.removable {
        "liberado".to_string()
    } else {
        format!("manter: {}", entry.reasons.join("; "))
    };
    format!(
        "- {} | {} | repo: {} | branch: {} | sessão: {} | run: {} | tarefa: {} | {}\n",
        entry.name,
        format_bytes(entry.size_bytes),
        repo,
        branch,
        session,
        run,
        task,
        status
    )
}

fn format_list(list: &CleanListResult, simulation: bool) -> String {
    let mut out = String::new();
    for w in &list.warnings {
        out.push_str(&format!("aviso: {w}\n"));
    }
    if !list.categories.is_empty() {
        let data_dir = list.worktrees_dir.parent().unwrap_or(&list.worktrees_dir);
        out.push_str(&format!(
            "uso de disco em {}: {}\n",
            data_dir.display(),
            format_bytes(list.data_dir_total_bytes)
        ));
        for cat in &list.categories {
            let suffix = if cat.category == "worktrees" || cat.removable_bytes > 0 {
                format!(", liberável: {}", format_bytes(cat.removable_bytes))
            } else {
                String::new()
            };
            out.push_str(&format!(
                "  - {}: {} ({} item(ns){})\n",
                cat.category,
                format_bytes(cat.bytes),
                cat.items,
                suffix
            ));
        }
    }
    if list.entries.is_empty() {
        out.push_str(&format!(
            "nenhum worktree em {}\n",
            list.worktrees_dir.display()
        ));
        if simulation {
            out.push_str("simulação (dry-run): nenhum arquivo ou worktree foi removido.\n");
        }
        return out;
    }
    for entry in &list.entries {
        out.push_str(&format_entry(entry));
    }
    let removable_count = list.entries.iter().filter(|e| e.removable).count();
    let kept_count = list.entries.len().saturating_sub(removable_count);
    out.push_str(&format!(
        "total: {} worktree(s), {} ({} liberado(s), {}; {} mantido(s))\n",
        list.entries.len(),
        format_bytes(list.total_bytes),
        removable_count,
        format_bytes(list.removable_bytes),
        kept_count
    ));
    if simulation {
        out.push_str("simulação (dry-run): nenhum arquivo ou worktree foi removido.\n");
    }
    out
}

fn format_apply(result: &CleanApplyResult) -> String {
    let mut out = String::new();
    for w in &result.warnings {
        out.push_str(&format!("aviso: {w}\n"));
    }
    for item in &result.removed {
        let branch = item.branch.as_deref().unwrap_or("-");
        out.push_str(&format!(
            "removido: {} ({}, branch mantida: {})\n",
            item.name,
            format_bytes(item.size_bytes),
            branch
        ));
    }
    for item in &result.kept {
        out.push_str(&format!(
            "mantido: {} ({})\n",
            item.name,
            item.reasons.join("; ")
        ));
    }
    out.push_str(&format!(
        "removidos: {}, mantidos: {}, espaço liberado: {}\n",
        result.removed.len(),
        result.kept.len(),
        format_bytes(result.freed_bytes)
    ));
    out
}
