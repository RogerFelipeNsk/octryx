//! Trait comum dos adapters de harness.

use std::path::Path;

use crate::sandbox::SandboxPath;

use crate::detect::StateDetector;
use crate::error::AdapterError;
use crate::plan::SpawnPlan;
use crate::spec::SessionSpec;

/// Resultado de comparar a versão instalada com a exercitada na Fase 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionCheck {
    /// Versão dos relatórios da Fase 0. Vazia quando o adapter não tem alvo.
    pub tested_version: &'static str,
    /// Primeira versão `major.minor.patch` encontrada em `output`.
    pub observed_version: Option<String>,
    /// Preenchido quando a versão falta ou difere da testada.
    pub warning: Option<String>,
}

impl VersionCheck {
    /// Adapter sem versão pinada na Fase 0.
    #[must_use]
    pub fn not_applicable() -> Self {
        Self {
            tested_version: "",
            observed_version: None,
            warning: None,
        }
    }

    /// Compara `output` (tipicamente stdout de `--version`) com a versão da Fase 0.
    #[must_use]
    pub fn compare(tested: &'static str, output: &str) -> Self {
        let observed = extract_version(output);
        let warning = match &observed {
            None => Some(format!(
                "não foi possível ler a versão (testada na Fase 0: {tested})"
            )),
            Some(found) if found == tested => None,
            Some(found) => Some(format!("versão {found} difere da testada ({tested})")),
        };
        Self {
            tested_version: tested,
            observed_version: observed,
            warning,
        }
    }
}

fn extract_version(output: &str) -> Option<String> {
    let mut parts = output.split(|ch: char| !ch.is_ascii_digit() && ch != '.');
    parts.find_map(|token| {
        let mut pieces = token.split('.');
        let major = pieces.next()?;
        let minor = pieces.next()?;
        let patch = pieces.next()?;
        if major.is_empty() || minor.is_empty() || patch.is_empty() {
            return None;
        }
        if pieces.next().is_some() {
            return None;
        }
        if [major, minor, patch]
            .iter()
            .all(|part| part.chars().all(|ch| ch.is_ascii_digit()))
        {
            Some(format!("{major}.{minor}.{patch}"))
        } else {
            None
        }
    })
}

/// Como preparar e observar um harness, sem depender do PTY nem do bus (F2).
pub trait Adapter {
    /// Id estável (`claude-code`, `codex`, `antigravity`, `pty-generic`).
    fn id(&self) -> &str;

    /// Diretórios de estado graváveis pelo adapter dentro do sandbox de SO (EXEC-013, R4).
    fn sandbox_state_dirs(&self, _home: &Path) -> Vec<SandboxPath> {
        Vec::new()
    }

    /// Caminhos de credenciais do próprio harness, relativos ao `HOME` (EXEC-017, T8).
    /// Quando este adapter está em uso (worker ou revisor), ficam fora da negação de leitura;
    /// para outros adapters e para checks, são negados.
    fn credential_paths(&self) -> &'static [&'static str] {
        &[]
    }

    /// Ajusta o plano quando o Octryx põe a sessão no sandbox de SO (EXEC-013). O seatbelt do
    /// macOS não aninha (`sandbox_apply` dá EPERM dentro de outro perfil): um harness que aplica o
    /// próprio sandbox tem de desligá-lo, e o perfil de fora passa a garantir os limites.
    fn adapt_plan_for_os_sandbox(&self, _plan: &mut SpawnPlan) {}

    /// Opções de linha de comando para `model` e `effort` do perfil. `None` quando o harness não
    /// tem uma forma conhecida de recebê-las.
    fn model_options(&self) -> Option<crate::ModelOptions> {
        None
    }

    /// Whether this harness accepts new input while a turn is busy.
    fn accepts_input_while_busy(&self) -> bool {
        false
    }

    /// Monta o plano de spawn. Não escreve nada (isso é [`crate::materialize`]).
    fn prepare(&self, spec: &SessionSpec) -> Result<SpawnPlan, AdapterError>;

    /// Detector novo para uma sessão. Deve filtrar mudança repetida.
    fn detector(&self, spec: &SessionSpec) -> Box<dyn StateDetector>;

    /// Argumentos usados para ler a versão (`--version`, por exemplo).
    fn version_args(&self) -> &'static [&'static str];

    /// Avisa quando a versão instalada difere da testada na Fase 0.
    fn check_version(&self, output: &str) -> VersionCheck;

    /// Como `octryx hook` deve responder ao harness para um evento, dada a decisão da
    /// política (D26). O padrão não imprime nada e sai com 0 (não bloqueia).
    fn hook_output(
        &self,
        _event: &str,
        _decision: Option<&octryx_core::api::HookDecision>,
    ) -> HookOutput {
        HookOutput::default()
    }

    /// Indica se o hook `PreToolUse` deste harness entrega texto ao agente na decisão `allow`
    /// (por exemplo, a nota do humano ao aprovar). Quando `false`, o daemon envia mensagem do runtime.
    fn hook_allow_carries_reason(&self) -> bool {
        false
    }

    /// Entradas de "pasta confiável" que o harness pode gravar na config global ao aceitar o
    /// modal de confiança para esta sessão (D27). O daemon registra quais **não existiam**
    /// antes do spawn e chama [`Adapter::forget_trust`] no fim da sessão só para essas.
    fn trust_entries(&self, _spec: &SessionSpec) -> Vec<TrustEntry> {
        Vec::new()
    }

    /// Indica se a entrada existe agora na config global do harness.
    fn trust_entry_exists(&self, _entry: &TrustEntry) -> Result<bool, AdapterError> {
        Ok(false)
    }

    /// Remove a entrada da config global do harness, preservando o resto do arquivo.
    fn forget_trust(&self, _entry: &TrustEntry) -> Result<(), AdapterError> {
        Ok(())
    }

    /// Plano de um revisor **oneshot** (Fase 4a, §11): não interativo, só leitura, saída JSON
    /// que respeite `verdict_schema_json` (o JSON Schema de `Verdict`). `prompt` traz o contrato
    /// da task, o diff e os vereditos anteriores.
    fn oneshot_plan(
        &self,
        _spec: &SessionSpec,
        _prompt: &str,
        _verdict_schema_json: &str,
    ) -> Result<SpawnPlan, AdapterError> {
        Err(AdapterError::Unsupported {
            adapter: self.id().to_string(),
            operation: "oneshot_plan".to_string(),
        })
    }

    /// Extrai da saída do processo oneshot o texto JSON do veredito (o harness pode embrulhar
    /// a resposta num envelope próprio). Não valida o veredito: isso é do daemon.
    fn parse_oneshot_output(&self, _stdout: &str) -> Result<String, AdapterError> {
        Err(AdapterError::Unsupported {
            adapter: self.id().to_string(),
            operation: "parse_oneshot_output".to_string(),
        })
    }
    /// Solicita compactação pelo canal nativo da sessão, sem bloquear nem escrever no PTY.
    /// Apenas adapters com um canal seguro devem implementar esta operação opcional.
    fn request_compaction(&self, _native_session_id: &str) -> Option<Result<(), AdapterError>> {
        None
    }

    /// Argumentos que retomam a conversa nativa do harness (§13), acrescentados ao plano de
    /// `prepare` na retomada. `None` quando o harness não retoma por id; o daemon então abre
    /// uma sessão nova e entrega o briefing.
    fn resume_args(&self, _native_session_id: &str) -> Option<Vec<String>> {
        None
    }
    /// Arquivo de lease (JSON com `pid`) que o harness mantém enquanto a conversa nativa está
    /// aberta por outro processo. Na retomada, o daemon espera o lease sumir ou o `pid` morrer
    /// antes de subir a sessão; só lê o arquivo. `None` quando o harness não usa lease.
    fn native_resume_lease(
        &self,
        _home: &std::path::Path,
        _native_session_id: &str,
    ) -> Option<std::path::PathBuf> {
        None
    }
}

/// Entrada de confiança em pasta na config global de um harness (D27).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TrustEntry {
    /// Arquivo de config (ex.: `~/.claude.json`, `~/.codex/config.toml`).
    pub config_file: std::path::PathBuf,
    /// Chave da pasta como o harness grava (caminho lógico ou resolvido).
    pub key: String,
}

/// Resposta de `octryx hook` ao harness: o que imprimir no stdout e o código de saída.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookOutput {
    /// Conteúdo do stdout (por exemplo, o JSON de decisão do harness).
    pub stdout: String,
    /// Conteúdo do stderr (por exemplo, o motivo do bloqueio).
    pub stderr: String,
    /// Código de saída (por exemplo, `2` bloqueia no Claude Code).
    pub exit_code: i32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_warning_only_when_different() {
        let same = VersionCheck::compare("2.1.329", "claude 2.1.329\n");
        assert!(same.warning.is_none());
        assert_eq!(same.observed_version.as_deref(), Some("2.1.329"));

        let other = VersionCheck::compare("0.169.0", "codex 0.170.0");
        assert!(other.warning.is_some());

        let missing = VersionCheck::compare("1.5.13", "sem numero");
        assert!(missing.observed_version.is_none());
        assert!(missing.warning.is_some());
    }
}
