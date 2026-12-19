use std::fmt;

use regex::Regex;

use crate::keys::{parse_key, Key};

pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;

/// Passo individual de um roteiro do `pty-probe`.
#[derive(Debug, Clone)]
pub enum Step {
    Sleep {
        ms: u64,
    },
    WaitIdle {
        idle_ms: u64,
        timeout_ms: u64,
    },
    WaitText {
        pattern: String,
        regex: Regex,
        timeout_ms: u64,
    },
    Send {
        text: String,
    },
    Paste {
        text: String,
    },
    Key {
        key: Key,
    },
    Snapshot {
        name: String,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
    ExpectExit {
        timeout_ms: u64,
    },
}

/// Linha de roteiro analisada com número de linha original.
#[derive(Debug, Clone)]
pub struct ScriptLine {
    pub line_no: usize,
    pub raw: String,
    pub step: Step,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub line_no: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "erro na linha {}: {}", self.line_no, self.message)
    }
}

impl std::error::Error for ParseError {}

/// Faz o parse completo de um roteiro.
pub fn parse_script(input: &str) -> Result<Vec<ScriptLine>, ParseError> {
    let mut steps = Vec::new();
    for (idx, raw_line) in input.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let step = parse_line(line_no, trimmed)?;
        steps.push(ScriptLine {
            line_no,
            raw: trimmed.to_string(),
            step,
        });
    }
    Ok(steps)
}

fn parse_line(line_no: usize, line: &str) -> Result<Step, ParseError> {
    let tokens = tokenize(line, line_no)?;
    if tokens.is_empty() {
        return Err(ParseError {
            line_no,
            message: "linha vazia inesperada".to_string(),
        });
    }

    let cmd = &tokens[0];
    let args = &tokens[1..];

    match cmd.as_str() {
        "sleep" => {
            expect_argc(line_no, cmd, args, 1, 1)?;
            let ms = parse_u64(line_no, "ms", &args[0])?;
            Ok(Step::Sleep { ms })
        }
        "wait_idle" => {
            expect_argc(line_no, cmd, args, 1, 2)?;
            let idle_ms = parse_u64(line_no, "idle_ms", &args[0])?;
            let timeout_ms = if args.len() == 2 {
                parse_u64(line_no, "timeout_ms", &args[1])?
            } else {
                DEFAULT_TIMEOUT_MS.max(idle_ms.saturating_mul(10))
            };
            Ok(Step::WaitIdle {
                idle_ms,
                timeout_ms,
            })
        }
        "wait_text" => {
            expect_argc(line_no, cmd, args, 1, 2)?;
            let pattern = args[0].clone();
            let regex = Regex::new(&pattern).map_err(|err| ParseError {
                line_no,
                message: format!("regex inválido '{pattern}': {err}"),
            })?;
            let timeout_ms = if args.len() == 2 {
                parse_u64(line_no, "timeout_ms", &args[1])?
            } else {
                DEFAULT_TIMEOUT_MS
            };
            Ok(Step::WaitText {
                pattern,
                regex,
                timeout_ms,
            })
        }
        "send" => {
            expect_argc(line_no, cmd, args, 1, 1)?;
            Ok(Step::Send {
                text: args[0].clone(),
            })
        }
        "paste" => {
            expect_argc(line_no, cmd, args, 1, 1)?;
            Ok(Step::Paste {
                text: args[0].clone(),
            })
        }
        "key" => {
            expect_argc(line_no, cmd, args, 1, 1)?;
            let key = parse_key(&args[0]).map_err(|err| ParseError {
                line_no,
                message: err.to_string(),
            })?;
            Ok(Step::Key { key })
        }
        "snapshot" => {
            expect_argc(line_no, cmd, args, 1, 1)?;
            let name = args[0].clone();
            if name.is_empty() || name.contains('/') || name.contains("..") {
                return Err(ParseError {
                    line_no,
                    message: format!("nome de snapshot inválido: '{name}'"),
                });
            }
            Ok(Step::Snapshot { name })
        }
        "resize" => {
            expect_argc(line_no, cmd, args, 2, 2)?;
            let cols = parse_non_zero_u16(line_no, "cols", &args[0])?;
            let rows = parse_non_zero_u16(line_no, "rows", &args[1])?;
            Ok(Step::Resize { cols, rows })
        }
        "expect_exit" => {
            expect_argc(line_no, cmd, args, 0, 1)?;
            let timeout_ms = if args.len() == 1 {
                parse_u64(line_no, "timeout_ms", &args[0])?
            } else {
                DEFAULT_TIMEOUT_MS
            };
            Ok(Step::ExpectExit { timeout_ms })
        }
        other => Err(ParseError {
            line_no,
            message: format!("passo desconhecido '{other}'"),
        }),
    }
}

fn expect_argc(
    line_no: usize,
    cmd: &str,
    args: &[String],
    min: usize,
    max: usize,
) -> Result<(), ParseError> {
    if args.len() < min || args.len() > max {
        return Err(ParseError {
            line_no,
            message: format!(
                "'{cmd}' espera entre {min} e {max} argumento(s), recebeu {}",
                args.len()
            ),
        });
    }
    Ok(())
}

fn parse_u64(line_no: usize, field: &str, value: &str) -> Result<u64, ParseError> {
    value.parse::<u64>().map_err(|_| ParseError {
        line_no,
        message: format!("'{field}' deve ser inteiro positivo, recebeu '{value}'"),
    })
}

fn parse_non_zero_u16(line_no: usize, field: &str, value: &str) -> Result<u16, ParseError> {
    let parsed = value.parse::<u16>().map_err(|_| ParseError {
        line_no,
        message: format!("'{field}' deve ser inteiro u16 válido, recebeu '{value}'"),
    })?;
    if parsed == 0 {
        return Err(ParseError {
            line_no,
            message: format!("'{field}' deve ser maior que zero"),
        });
    }
    Ok(parsed)
}

/// Tokeniza uma linha suportando strings entre aspas duplas com `\n`, `\t`, `\\`, `\"`, `\r`
/// e comentários inline iniciados por `#` fora de aspas.
fn tokenize(line: &str, line_no: usize) -> Result<Vec<String>, ParseError> {
    let mut tokens = Vec::new();
    let mut chars = line.chars().peekable();

    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        if ch == '#' {
            break;
        }
        if ch == '"' {
            chars.next();
            let mut buf = String::new();
            let mut closed = false;
            while let Some(c) = chars.next() {
                if c == '"' {
                    closed = true;
                    break;
                }
                if c == '\\' {
                    let esc = chars.next().ok_or_else(|| ParseError {
                        line_no,
                        message: "escape incompleto no fim da string".to_string(),
                    })?;
                    push_escape(&mut buf, esc);
                } else {
                    buf.push(c);
                }
            }
            if !closed {
                return Err(ParseError {
                    line_no,
                    message: "aspas não fechadas".to_string(),
                });
            }
            tokens.push(buf);
        } else {
            let mut buf = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                chars.next();
                if c == '\\' {
                    let esc = chars.next().ok_or_else(|| ParseError {
                        line_no,
                        message: "escape incompleto no fim do token".to_string(),
                    })?;
                    push_escape(&mut buf, esc);
                } else {
                    buf.push(c);
                }
            }
            tokens.push(buf);
        }
    }

    Ok(tokens)
}

fn push_escape(buf: &mut String, esc: char) {
    match esc {
        'n' => buf.push('\n'),
        't' => buf.push('\t'),
        'r' => buf.push('\r'),
        '\\' => buf.push('\\'),
        '"' => buf.push('"'),
        other => {
            // Preserva escapes de regex como \s, \d, \?, \. sem exigir barra dupla.
            buf.push('\\');
            buf.push(other);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_step_kinds() {
        let src = r#"
            # comentário inicial
            sleep 100
            wait_idle 250 3000
            wait_text "ola\s+roger" 5000
            send "ola mundo\n\t\\"
            paste "linha1\nlinha2"
            key Enter
            snapshot tela_1 # comentário inline
            resize 80 24
            expect_exit 2000
        "#;
        let parsed = parse_script(src).expect("roteiro válido");
        assert_eq!(parsed.len(), 9);
        assert!(matches!(parsed[0].step, Step::Sleep { ms: 100 }));
        assert!(matches!(
            parsed[1].step,
            Step::WaitIdle {
                idle_ms: 250,
                timeout_ms: 3000
            }
        ));
        assert!(matches!(
            parsed[2].step,
            Step::WaitText {
                timeout_ms: 5000,
                ..
            }
        ));
        match &parsed[3].step {
            Step::Send { text } => assert_eq!(text, "ola mundo\n\t\\"),
            other => panic!("esperava Send, veio {other:?}"),
        }
        match &parsed[4].step {
            Step::Paste { text } => assert_eq!(text, "linha1\nlinha2"),
            other => panic!("esperava Paste, veio {other:?}"),
        }
        assert!(matches!(parsed[5].step, Step::Key { key: Key::Enter }));
        match &parsed[6].step {
            Step::Snapshot { name } => assert_eq!(name, "tela_1"),
            other => panic!("esperava Snapshot, veio {other:?}"),
        }
        assert!(matches!(
            parsed[7].step,
            Step::Resize { cols: 80, rows: 24 }
        ));
        assert!(matches!(
            parsed[8].step,
            Step::ExpectExit { timeout_ms: 2000 }
        ));
    }

    #[test]
    fn parses_unquoted_escapes_and_optional_timeouts() {
        let src = "send roger\\n\nwait_idle 100\nwait_text ok\nexpect_exit\n";
        let parsed = parse_script(src).unwrap();
        assert_eq!(parsed.len(), 4);
        match &parsed[0].step {
            Step::Send { text } => assert_eq!(text, "roger\n"),
            other => panic!("esperava Send, veio {other:?}"),
        }
        assert!(matches!(
            parsed[1].step,
            Step::WaitIdle {
                idle_ms: 100,
                timeout_ms: DEFAULT_TIMEOUT_MS
            }
        ));
        assert!(matches!(
            parsed[2].step,
            Step::WaitText {
                timeout_ms: DEFAULT_TIMEOUT_MS,
                ..
            }
        ));
        assert!(matches!(
            parsed[3].step,
            Step::ExpectExit {
                timeout_ms: DEFAULT_TIMEOUT_MS
            }
        ));
    }

    #[test]
    fn rejects_invalid_steps_with_line_numbers() {
        assert_eq!(parse_script("unknown 123").unwrap_err().line_no, 1);
        assert_eq!(parse_script("\nsleep abc").unwrap_err().line_no, 2);
        assert_eq!(parse_script("send \"sem fechar").unwrap_err().line_no, 1);
        assert_eq!(
            parse_script("wait_text \"[unclosed\"").unwrap_err().line_no,
            1
        );
        assert_eq!(parse_script("resize 0 24").unwrap_err().line_no, 1);
        assert_eq!(parse_script("key InvalidKey").unwrap_err().line_no, 1);
        assert_eq!(parse_script("snapshot a/b").unwrap_err().line_no, 1);
        assert_eq!(parse_script("sleep 10 extra").unwrap_err().line_no, 1);
    }
}
