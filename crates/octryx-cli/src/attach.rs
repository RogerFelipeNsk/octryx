//! Cliente `octryx attach`: JSON-RPC `session.attach` e depois [`AttachFrame`].

use anyhow::{Context, Result, bail};
use octryx_core::api::{AttachFrame, SessionAttachParams, SessionInfo};
use octryx_core::{OctryxConfig, SessionId};
use std::io::Write;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::signal::unix::{SignalKind, signal};

use crate::client::ControlClient;
use crate::prefix::{PrefixAction, PrefixMachine, parse_prefix_key};
use crate::raw::RawGuard;
use crate::term;

/// Como o attach terminou, depois de restaurar o terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachOutcome {
    /// `Ctrl-] d` (ou sinal): sessão segue viva.
    Detached,
    /// O daemon enviou `Exit`.
    Exited(Option<i32>),
}

/// Conecta ao PTY da sessão e espelha o terminal até detach ou `Exit`.
pub async fn run(client: ControlClient, session_id: String) -> Result<AttachOutcome> {
    let session_id = SessionId::new(session_id)?;
    let (cols, rows) = term::size();
    let params = SessionAttachParams {
        session_id: session_id.clone(),
        cols,
        rows,
    };
    let (result, mut conn) = client.session_attach(params).await?;
    let info: SessionInfo =
        serde_json::from_value(result).context("resposta de session.attach inválida")?;

    let mut guard = RawGuard::enter();
    let mut prefix = PrefixMachine::new(load_prefix_byte());
    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut sock_buf = Vec::new();
    let mut in_buf = [0u8; 1024];
    let mut sock_read = [0u8; 8192];
    let mut sigwinch = signal(SignalKind::window_change()).context("SIGWINCH")?;
    let mut sigterm = signal(SignalKind::terminate()).context("SIGTERM")?;
    let mut sigint = signal(SignalKind::interrupt()).context("SIGINT")?;

    send_frame(&mut conn.writer, &AttachFrame::Resize { cols, rows }).await?;
    send_frame(&mut conn.writer, &AttachFrame::Focus).await?;

    let outcome = loop {
        tokio::select! {
            n = conn.reader.read(&mut sock_read) => {
                let n = n.context("leitura do attach")?;
                if n == 0 {
                    break AttachOutcome::Detached;
                }
                sock_buf.extend_from_slice(&sock_read[..n]);
                match drain_frames(&mut sock_buf) {
                    Ok(frames) => {
                        let mut done = None;
                        for frame in frames {
                            match frame {
                                AttachFrame::Data(bytes) => {
                                    stdout.write_all(&bytes).await?;
                                    stdout.flush().await?;
                                }
                                AttachFrame::State(_) => {}
                                AttachFrame::Exit(code) => {
                                    done = Some(AttachOutcome::Exited(code));
                                    break;
                                }
                                AttachFrame::Resize { .. }
                                | AttachFrame::Focus
                                | AttachFrame::Detach => {}
                            }
                        }
                        if let Some(end) = done {
                            break end;
                        }
                    }
                    Err(err) => {
                        bail!("frame de attach inválido: {err}");
                    }
                }
            }
            n = stdin.read(&mut in_buf) => {
                let n = n.context("leitura do teclado")?;
                if n == 0 {
                    send_frame(&mut conn.writer, &AttachFrame::Detach).await.ok();
                    break AttachOutcome::Detached;
                }
                let mut detach = false;
                for action in prefix.handle_bytes(&in_buf[..n]) {
                    match action {
                        PrefixAction::Forward(bytes) if !bytes.is_empty() => {
                            send_frame(&mut conn.writer, &AttachFrame::Data(bytes)).await?;
                        }
                        PrefixAction::RenewClaude=>{
                            stdout.flush().await?;
                            crate::launcher::renew_from_terminal(&info.adapter,&mut guard);
                            send_frame(&mut conn.writer,&AttachFrame::Focus).await?;
                            break;
                        }
                        PrefixAction::Detach => {
                            send_frame(&mut conn.writer, &AttachFrame::Detach).await.ok();
                            detach = true;
                            break;
                        }
                        PrefixAction::Forward(_)
                        | PrefixAction::SwitchLead
                        | PrefixAction::SwitchSlot(_)
                        | PrefixAction::ShowList
                        | PrefixAction::HideOverlay
                        | PrefixAction::PauseRun
                        | PrefixAction::ShowApproval
                        | PrefixAction::DecideApproval(_)
                        | PrefixAction::ShowEvents
                        | PrefixAction::ShowTakeover => {}
                    }
                }
                if detach {
                    break AttachOutcome::Detached;
                }
            }
            _ = sigwinch.recv() => {
                let (cols, rows) = term::size();
                send_frame(&mut conn.writer, &AttachFrame::Resize { cols, rows }).await?;
            }
            _ = sigterm.recv() => {
                send_frame(&mut conn.writer, &AttachFrame::Detach).await.ok();
                break AttachOutcome::Detached;
            }
            _ = sigint.recv() => {
                send_frame(&mut conn.writer, &AttachFrame::Detach).await.ok();
                break AttachOutcome::Detached;
            }
        }
    };

    let _ = stdout.flush().await;
    guard.restore();
    match outcome {
        AttachOutcome::Exited(Some(code)) => {
            writeln!(
                std::io::stderr(),
                "sessão {session_id} encerrada (código {code})"
            )?;
        }
        AttachOutcome::Exited(None) => {
            writeln!(std::io::stderr(), "sessão {session_id} encerrada")?;
        }
        AttachOutcome::Detached => {}
    }
    Ok(outcome)
}

pub(crate) fn load_prefix_byte() -> u8 {
    std::env::current_dir()
        .ok()
        .and_then(|cwd| OctryxConfig::load_project(&cwd).ok())
        .and_then(|cfg| parse_prefix_key(&cfg.ui.prefix_key))
        .unwrap_or(0x1d)
}

pub(crate) async fn send_frame(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    frame: &AttachFrame,
) -> Result<()> {
    writer.write_all(&frame.encode()).await?;
    writer.flush().await?;
    Ok(())
}

fn drain_frames(buf: &mut Vec<u8>) -> Result<Vec<AttachFrame>, octryx_core::api::FrameError> {
    let mut frames = Vec::new();
    loop {
        match AttachFrame::decode(buf)? {
            None => break,
            Some((frame, used)) => {
                buf.drain(..used);
                frames.push(frame);
            }
        }
    }
    Ok(frames)
}
