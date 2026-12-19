//! Marcador que identifica um arquivo criado pelo Octryx numa sessão (F6, D17).
//!
//! O marcador é o campo JSON `"_octryx": "<session-id>"` ou uma linha de
//! comentário `# _octryx: <session-id>` (também `//` ou `<!-- ... -->`).

/// Campo JSON pronto para embutir num objeto, sem chaves externas.
#[must_use]
pub fn json_marker_field(session_id: &str) -> String {
    format!(r#""_octryx": "{session_id}""#)
}

/// Linha de comentário shell/YAML/Markdown que carrega o marcador.
#[must_use]
pub fn comment_marker_line(session_id: &str) -> String {
    format!("# _octryx: {session_id}")
}

/// Indica se `contents` já pertence a esta sessão.
#[must_use]
pub fn contents_have_marker(contents: &str, session_id: &str) -> bool {
    json_marker_present(contents, session_id)
        || contents
            .lines()
            .any(|line| comment_marker_present(line, session_id))
}

fn json_marker_present(contents: &str, session_id: &str) -> bool {
    let key = "\"_octryx\"";
    let quoted = format!("\"{session_id}\"");
    let mut rest = contents;
    while let Some(idx) = rest.find(key) {
        let after = rest[idx + key.len()..].trim_start();
        if let Some(after_colon) = after.strip_prefix(':') {
            let after_colon = after_colon.trim_start();
            if after_colon.starts_with(&quoted) {
                let boundary = after_colon[quoted.len()..].chars().next();
                if boundary.is_none_or(|ch| !ch.is_ascii_alphanumeric() && ch != '_' && ch != '-') {
                    return true;
                }
            }
        }
        rest = &rest[idx + key.len()..];
    }
    false
}

fn comment_marker_present(line: &str, session_id: &str) -> bool {
    let mut text = line.trim();
    if let Some(rest) = text.strip_prefix('#') {
        text = rest.trim();
    } else if let Some(rest) = text.strip_prefix("//") {
        text = rest.trim();
    } else if let Some(rest) = text.strip_prefix("<!--") {
        text = rest.trim().trim_end_matches("-->").trim();
    }
    let Some(rest) = text.strip_prefix("_octryx:") else {
        return false;
    };
    rest.trim() == session_id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_and_comment_markers_match_only_the_session() {
        let id = "sess-1";
        assert!(contents_have_marker(
            &format!("{{{}}}", json_marker_field(id)),
            id
        ));
        assert!(contents_have_marker(&comment_marker_line(id), id));
        assert!(contents_have_marker(&format!("// _octryx: {id}"), id));
        assert!(contents_have_marker(&format!("<!-- _octryx: {id} -->"), id));
        assert!(!contents_have_marker("notas do usuário\n", id));
        assert!(!contents_have_marker(&json_marker_field("sess-10"), id));
        assert!(!contents_have_marker("# _octryx: sess-10", id));
    }
}
