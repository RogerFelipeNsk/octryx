use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use clap::Parser;
use pty_lab::mux::split_commands;
use pty_lab::{
    parse_key, render_session_list_overlay, Key, MuxAction, PrefixMode, PrefixStateMachine,
    PtySession, SessionConfig, SessionStatusInfo,
};

static RESIZE_PENDING: AtomicBool = AtomicBool::new(false);
static TERM_PENDING: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_sigwinch(_: libc::c_int) {
    RESIZE_PENDING.store(true, Ordering::SeqCst);
}

extern "C" fn handle_sigterm(_: libc::c_int) {
    TERM_PENDING.store(true, Ordering::SeqCst);
}

#[derive(Debug, Parser)]
#[command(
    name = "mini-mux",
    about = "Multiplexador mínimo de PTYs com passthrough e tecla de prefixo"
)]
struct Cli {
    /// Tecla de prefixo (ex.: C-o, C-])
    #[arg(long, default_value = "C-o")]
    prefix: String,

    /// Comandos separados por `:::` após `--`
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    commands: Vec<String>,
}

enum MuxEvent {
    Stdin(Vec<u8>),
    StdinEof,
    PtyOutput { idx: usize, bytes: Vec<u8> },
    PtyEof { idx: usize },
}

struct ManagedSession {
    label: String,
    session: PtySession,
    exited: bool,
    exit_code: Option<u32>,
}

struct RawTerminalGuard {
    fd: libc::c_int,
    original: libc::termios,
}

impl RawTerminalGuard {
    fn enter() -> io::Result<Self> {
        let fd = io::stdin().as_raw_fd();
        if unsafe { libc::isatty(fd) } != 1 {
            return Err(io::Error::other("stdin precisa ser um TTY interativo"));
        }

        let mut original: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut original) } != 0 {
            return Err(io::Error::last_os_error());
        }

        let mut raw = original;
        unsafe {
            libc::cfmakeraw(&mut raw);
        }
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }

        let mut out = io::stdout();
        let _ = out.write_all(b"\x1b[?1049h\x1b[2J\x1b[H");
        let _ = out.flush();

        Ok(Self { fd, original })
    }
}

impl Drop for RawTerminalGuard {
    fn drop(&mut self) {
        let mut out = io::stdout();
        let _ = out.write_all(
            b"\x1b[0m\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[?1049l\x1b[?25h",
        );
        let _ = out.flush();
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSAFLUSH, &self.original);
        }
    }
}

fn query_terminal_size() -> (u16, u16) {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let fd = io::stdout().as_raw_fd();
    if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 && ws.ws_row > 0
    {
        (ws.ws_col, ws.ws_row)
    } else {
        (120, 40)
    }
}

fn install_signal_handlers() {
    unsafe {
        let mut sa_winch: libc::sigaction = std::mem::zeroed();
        sa_winch.sa_sigaction = handle_sigwinch as *const () as usize;
        sa_winch.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut sa_winch.sa_mask);
        libc::sigaction(libc::SIGWINCH, &sa_winch, std::ptr::null_mut());

        let mut sa_term: libc::sigaction = std::mem::zeroed();
        sa_term.sa_sigaction = handle_sigterm as *const () as usize;
        sa_term.sa_flags = 0;
        libc::sigemptyset(&mut sa_term.sa_mask);
        libc::sigaction(libc::SIGTERM, &sa_term, std::ptr::null_mut());
    }
}

fn redraw_session(session: &PtySession) -> io::Result<()> {
    let mut out = io::stdout();
    // Limpa modos residuais (mouse/bracketed paste/atributos) da sessão anterior e redesenha via vt100.
    out.write_all(b"\x1b[0m\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[2J\x1b[H")?;
    let formatted = session.screen_state_formatted();
    out.write_all(formatted.as_bytes())?;
    out.flush()
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let prefix_byte = match parse_key(&cli.prefix) {
        Ok(Key::Ctrl(b)) => b,
        Ok(_) | Err(_) => {
            eprintln!(
                "erro: --prefix deve ser uma tecla Ctrl válida (ex.: C-o, C-]), recebeu '{}'",
                cli.prefix
            );
            return ExitCode::from(2);
        }
    };

    let cmd_specs = match split_commands(&cli.commands) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("erro nos comandos: {err}");
            return ExitCode::from(2);
        }
    };

    let _raw_guard = match RawTerminalGuard::enter() {
        Ok(g) => g,
        Err(err) => {
            eprintln!("erro ao entrar em modo raw: {err}");
            return ExitCode::FAILURE;
        }
    };

    install_signal_handlers();

    let (mut cols, mut rows) = query_terminal_size();
    let (tx, rx) = mpsc::channel::<MuxEvent>();

    let mut sessions = Vec::with_capacity(cmd_specs.len());
    for (idx, spec) in cmd_specs.into_iter().enumerate() {
        let (cmd, args) = spec.split_first().expect("comando não vazio");
        let label = if args.is_empty() {
            cmd.clone()
        } else {
            format!("{cmd} {}", args.join(" "))
        };
        let tx_out = tx.clone();
        let tx_eof = tx.clone();
        let spawned = PtySession::spawn(
            SessionConfig {
                command: cmd.clone(),
                args: args.to_vec(),
                cols,
                rows,
                scrollback: 2000,
                raw_log_path: None,
                cwd: None,
                on_output: Some(Arc::new(move |bytes| {
                    let _ = tx_out.send(MuxEvent::PtyOutput {
                        idx,
                        bytes: bytes.to_vec(),
                    });
                })),
                on_eof: Some(Arc::new(move || {
                    let _ = tx_eof.send(MuxEvent::PtyEof { idx });
                })),
            },
            None,
        );

        match spawned {
            Ok(session) => sessions.push(ManagedSession {
                label,
                session,
                exited: false,
                exit_code: None,
            }),
            Err(err) => {
                drop(_raw_guard);
                eprintln!("erro ao iniciar sessão {}: {err}", idx + 1);
                return ExitCode::FAILURE;
            }
        }
    }

    let tx_stdin = tx.clone();
    thread::spawn(move || {
        let mut stdin = io::stdin();
        let mut buf = [0u8; 1024];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => {
                    let _ = tx_stdin.send(MuxEvent::StdinEof);
                    break;
                }
                Ok(n) => {
                    if tx_stdin.send(MuxEvent::Stdin(buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    });

    let mut active_idx: usize = 0;
    let mut sm = PrefixStateMachine::new(prefix_byte);
    let _ = redraw_session(&sessions[active_idx].session);

    loop {
        if TERM_PENDING.load(Ordering::SeqCst) {
            break;
        }

        if RESIZE_PENDING.swap(false, Ordering::SeqCst) {
            let (new_cols, new_rows) = query_terminal_size();
            if new_cols != cols || new_rows != rows {
                cols = new_cols;
                rows = new_rows;
                let _ = sessions[active_idx].session.resize(cols, rows);
                if sm.mode() == PrefixMode::OverlayList {
                    let _ = redraw_session(&sessions[active_idx].session);
                    let infos = build_status_infos(&sessions, active_idx);
                    let overlay = render_session_list_overlay(&infos, &cli.prefix, cols, rows);
                    let mut out = io::stdout();
                    let _ = out.write_all(overlay.as_bytes());
                    let _ = out.flush();
                }
            }
        }

        for s in &mut sessions {
            if !s.exited {
                if let Ok(Some(status)) = s.session.try_wait() {
                    s.exited = true;
                    s.exit_code = Some(status.exit_code());
                }
            }
        }

        if sessions.iter().all(|s| s.exited) {
            break;
        }

        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(MuxEvent::PtyOutput { idx, bytes }) => {
                if idx == active_idx && sm.mode() != PrefixMode::OverlayList {
                    let mut out = io::stdout();
                    let _ = out.write_all(&bytes);
                    let _ = out.flush();
                } else if idx != active_idx && bytes.windows(4).any(|w| w == b"\x1b[6n") {
                    // Responde DSR de posição de cursor para sessões em background (ex.: Codex após resize).
                    let (r, c) = sessions[idx].session.cursor_position();
                    let reply = format!("\x1b[{};{}R", r + 1, c + 1);
                    let _ = sessions[idx].session.send_bytes(reply.as_bytes());
                }
            }
            Ok(MuxEvent::PtyEof { idx }) => {
                if let Ok(Some(status)) = sessions[idx].session.try_wait() {
                    sessions[idx].exited = true;
                    sessions[idx].exit_code = Some(status.exit_code());
                } else {
                    sessions[idx].exited = true;
                }
                if sessions.iter().all(|s| s.exited) {
                    break;
                }
                if sm.mode() == PrefixMode::OverlayList {
                    let infos = build_status_infos(&sessions, active_idx);
                    let overlay = render_session_list_overlay(&infos, &cli.prefix, cols, rows);
                    let mut out = io::stdout();
                    let _ = out.write_all(overlay.as_bytes());
                    let _ = out.flush();
                }
            }
            Ok(MuxEvent::StdinEof) => break,
            Ok(MuxEvent::Stdin(bytes)) => {
                let mut should_quit = false;
                for action in sm.handle_bytes(&bytes) {
                    match action {
                        MuxAction::ForwardBytes(data) => {
                            let _ = sessions[active_idx].session.send_bytes(&data);
                        }
                        MuxAction::SwitchSession(target) => {
                            if target < sessions.len() {
                                active_idx = target;
                                let (cur_cols, cur_rows) =
                                    sessions[active_idx].session.screen_size();
                                if cur_cols != cols || cur_rows != rows {
                                    let _ = sessions[active_idx].session.resize(cols, rows);
                                }
                                let _ = redraw_session(&sessions[active_idx].session);
                            } else if sm.mode() == PrefixMode::Passthrough {
                                let _ = redraw_session(&sessions[active_idx].session);
                            }
                        }
                        MuxAction::ShowListOverlay => {
                            let infos = build_status_infos(&sessions, active_idx);
                            let overlay =
                                render_session_list_overlay(&infos, &cli.prefix, cols, rows);
                            let mut out = io::stdout();
                            let _ = out.write_all(overlay.as_bytes());
                            let _ = out.flush();
                        }
                        MuxAction::HideOverlay => {
                            let _ = redraw_session(&sessions[active_idx].session);
                        }
                        MuxAction::Quit => {
                            should_quit = true;
                            break;
                        }
                        MuxAction::Noop => {}
                    }
                }
                if should_quit {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    for s in &mut sessions {
        s.session.terminate();
    }

    ExitCode::SUCCESS
}

fn build_status_infos(sessions: &[ManagedSession], active_idx: usize) -> Vec<SessionStatusInfo> {
    sessions
        .iter()
        .enumerate()
        .map(|(i, s)| SessionStatusInfo {
            index_1based: i + 1,
            label: s.label.clone(),
            active: i == active_idx,
            running: !s.exited,
            exit_code: s.exit_code,
        })
        .collect()
}
