# Telas de inicialização (TASK-B1)

Capturadas com `pty-probe` (`spikes/pty-lab`, sem alterá-lo) em pastas temporárias. Sanitizadas: caminhos de usuário, e-mail e workdirs de probe viraram `/tmp/project` e `user@example.com`.

| Arquivo | Harness | Modal |
| --- | --- | --- |
| `claude-folder-trust.txt` | Claude Code 2.1.329 | `FolderTrust` ("Quick safety check") |
| `claude-idle.txt` | Claude Code 2.1.329 | UI principal, sem modal |
| `codex-update-available.txt` | Codex 0.169.0 | `UpdateAvailable` |
| `codex-folder-trust.txt` | Codex 0.169.0 | `FolderTrust` ("Trust this folder?") |
| `codex-idle.txt` | Codex 0.169.0 | UI principal |
| `agy-folder-trust.txt` | agy 1.5.13 | `FolderTrust` |
| `agy-announcement.txt` | agy 1.5.13 | `Announcement` ("Introducing … esc to dismiss") |
| `agy-idle.txt` | agy 1.5.13 | UI principal |
