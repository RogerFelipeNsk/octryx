import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

type View = {
  readiness?: {
    item: string;
    estado: string;
    evidencia: string;
    proximo: string;
  }[];
  path: string;
  revision: string;
  workers: number;
  minutes: number;
  workers_source: string;
  minutes_source: string;
};
const names = { workers: "Workers simultâneos", minutes: "Minutos por rodada" };
const origins: Record<string, string> = {
  global: "Global",
  project: "Projeto",
  default: "Padrão",
};
type Field = keyof typeof names;

function Editor({ runId }: { runId?: string }) {
  const [view, setView] = useState<View>();
  const [field, select] = useState<Field>("workers");
  const [value, edit] = useState("");
  const [preview, setPreview] = useState(false);
  const [busy, lock] = useState(false);
  const [message, report] = useState("");
  const [refresh, reload] = useState(0);
  const n = Number(value);
  useEffect(() => {
    let active = true;
    invoke<View>("settings", { runId })
      .then((v) => {
        if (active) {
          setView(v);
          edit(String(v.workers));
          select("workers");
          report("");
        }
      })
      .catch(() => {
        if (active)
          report(
            "Não foi possível ler a configuração. Confira a pasta e a sintaxe dos arquivos TOML.",
          );
      });
    return () => {
      active = false;
    };
  }, [runId, refresh]);
  async function save() {
    if (!view || !preview || busy) return;
    lock(true);
    try {
      const updated = await invoke<View>("settings", {
        runId,
        change: { field, value: n, revision: view.revision },
      });
      setView(updated);
      report(
        "Configuração salva. As próximas execuções usarão os novos valores.",
      );
    } catch (error) {
      report(
        error === "changed"
          ? "O arquivo mudou. Recarregue antes de editar."
          : "Alteração recusada. Confira o valor, as permissões e a política global.",
      );
    } finally {
      lock(false);
      setPreview(false);
    }
  }
  return (
    <div className="editor">
      {view && (
        <>
          <code>{view.path}</code>
          {view.readiness && (
            <details className="readiness">
              <summary>
                Prontidão do projeto ·{" "}
                {view.readiness.some((c) => c.estado === "bloqueado")
                  ? "Ação necessária"
                  : "Sem bloqueios detectados"}
              </summary>
              {view.readiness.map((c) => (
                <div key={c.item}>
                  <strong>{c.item}</strong> · {c.estado}
                  {c.evidencia && <code>{c.evidencia}</code>}
                  {c.proximo && <p>{c.proximo}</p>}
                </div>
              ))}
              <small>Leitura local. Nenhum teste foi executado.</small>
            </details>
          )}
          {Object.entries(names).map(([k, title]) => {
            const key = k as Field;
            return (
              <button
                key={key}
                disabled={busy}
                aria-pressed={key === field}
                onClick={() => {
                  select(key);
                  edit(String(view[key]));
                  setPreview(false);
                  report("");
                }}
              >
                {title}
                <span>
                  {view[key]} ·{" "}
                  {
                    origins[
                      view[
                        (key + "_source") as "workers_source" | "minutes_source"
                      ]
                    ]
                  }
                </span>
              </button>
            );
          })}
          <label>
            {names[field]}
            <input
              type="number"
              min="1"
              max="4294967295"
              value={value}
              disabled={preview || busy}
              onChange={(e) => edit(e.target.value)}
            />
          </label>
          {preview && (
            <p>
              {names[field]} · {view[field]} → {n} ·{" "}
              {runId
                ? "Projeto selecionado"
                : "Global, salvo quando houver uma opção de projeto"}
            </p>
          )}
          <div className="buttons">
            <button
              disabled={busy}
              onClick={() => {
                edit(String(view[field]));
                setPreview(false);
                report("");
              }}
            >
              Cancelar
            </button>
            {preview ? (
              <button disabled={busy} className="primary" onClick={save}>
                Confirmar gravação
              </button>
            ) : (
              <button
                className="primary"
                disabled={
                  !Number.isInteger(n) || n < 1 || n > 4294967295 || busy
                }
                onClick={() => setPreview(true)}
              >
                Revisar alteração
              </button>
            )}
          </div>
        </>
      )}
      {message && <p role="status">{message}</p>}
      <button
        disabled={busy}
        onClick={() => {
          setView(undefined);
          setPreview(false);
          reload((x) => x + 1);
        }}
      >
        Recarregar
      </button>
    </div>
  );
}

type DiskUsageCategory = {
  category: string;
  bytes: number;
  items: number;
  removable_bytes: number;
};

type CleanWorktreeEntry = {
  name: string;
  path: string;
  size_bytes: number;
  removable: boolean;
  reasons: string[];
};

type StorageSummary = {
  worktrees_dir: string;
  total_bytes: number;
  removable_bytes: number;
  data_dir_total_bytes: number;
  categories: DiskUsageCategory[];
  entries: CleanWorktreeEntry[];
  warnings: string[];
};

const categoryLabels: Record<string, string> = {
  worktrees: "Worktrees",
  sessions: "Sessões",
  database: "Banco de dados",
  boards: "Quadros",
  runs: "Execuções",
  sandbox: "Sandbox",
  other: "Outros",
};

function formatBytes(bytes: number): string {
  const kib = 1024;
  const mib = kib * 1024;
  const gib = mib * 1024;
  if (bytes >= gib) return `${(bytes / gib).toFixed(1)} GiB`;
  if (bytes >= mib) return `${(bytes / mib).toFixed(1)} MiB`;
  if (bytes >= kib) return `${(bytes / kib).toFixed(1)} KiB`;
  return `${bytes} B`;
}

const storageErrors: Record<string, string> = {
  timeout:
    "A leitura de uso de disco excedeu o tempo limite. Tente novamente em instantes.",
  offline:
    "Não foi possível conectar ao daemon para consultar o uso de disco. Confira se o octryxd está em execução.",
  forbidden:
    "Consulta de uso de disco permitida apenas na janela principal fora de sessões de agente.",
  directory:
    "Verifique o caminho de OCTRYX_DATA_DIR e o limite do socket local.",
  protocol: "Não foi possível interpretar a resposta de clean.list do daemon.",
};

function StorageOverview() {
  const [summary, setSummary] = useState<StorageSummary>();
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(false);
  const [refresh, reload] = useState(0);

  useEffect(() => {
    let active = true;
    setLoading(true);
    setError("");
    Promise.resolve()
      .then(() => invoke<StorageSummary>("storage_summary"))
      .then((result) => {
        if (active) {
          setSummary(result);
          setError("");
          setLoading(false);
        }
      })
      .catch((cause) => {
        if (active) {
          const code = typeof cause === "string" ? cause : "";
          setSummary(undefined);
          setError(
            storageErrors[code] ?? "Não foi possível consultar o uso de disco.",
          );
          setLoading(false);
        }
      });
    return () => {
      active = false;
    };
  }, [refresh]);

  const removableCount = summary
    ? summary.entries.filter((entry) => entry.removable).length
    : 0;
  const keptCount = summary ? summary.entries.length - removableCount : 0;

  return (
    <div className="editor">
      <h2>Uso de disco e limpeza simulada</h2>
      <p>
        Simulação somente leitura. A interface não apaga arquivos nem worktrees.
      </p>
      {summary && (
        <>
          <p>
            Total em disco: <strong>{formatBytes(summary.data_dir_total_bytes)}</strong>{" "}
            · Liberável (simulado):{" "}
            <strong>{formatBytes(summary.removable_bytes)}</strong> · Worktrees:{" "}
            {removableCount} liberado(s), {keptCount} mantido(s)
          </p>
          {summary.warnings.map((warning, index) => (
            <p key={index} role="status">
              Aviso: {warning}
            </p>
          ))}
          {summary.categories.length > 0 && (
            <div className="readiness">
              {summary.categories.map((cat) => (
                <div key={cat.category}>
                  <strong>{categoryLabels[cat.category] ?? cat.category}</strong>{" "}
                  · {formatBytes(cat.bytes)} · {cat.items} item(ns)
                  {(cat.category === "worktrees" || cat.removable_bytes > 0) && (
                    <span>
                      {" "}
                      · liberável: {formatBytes(cat.removable_bytes)}
                    </span>
                  )}
                </div>
              ))}
            </div>
          )}
          {summary.entries.length > 0 && (
            <details className="readiness">
              <summary>
                Worktrees inspecionados ({summary.entries.length})
              </summary>
              {summary.entries.map((entry) => (
                <div key={entry.name}>
                  <strong>{entry.name}</strong> · {formatBytes(entry.size_bytes)}{" "}
                  ·{" "}
                  {entry.removable
                    ? "liberado (simulação)"
                    : `manter: ${entry.reasons.join("; ") || "protegido"}`}
                </div>
              ))}
              <small>Nenhum arquivo ou worktree foi removido.</small>
            </details>
          )}
        </>
      )}
      {loading && <p role="status">Consultando uso de disco...</p>}
      {error && <p role="status">{error}</p>}
      <button
        disabled={loading}
        onClick={() => reload((value) => value + 1)}
      >
        {loading ? "Atualizando uso de disco..." : "Atualizar uso de disco"}
      </button>
    </div>
  );
}

export function Settings({
  folder,
  runId,
  notifications,
  setNotifications,
}: {
  folder: string;
  runId?: string;
  notifications: boolean;
  setNotifications: (v: boolean) => void;
}) {
  const [start, setStart] = useState<boolean>();
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    invoke<boolean>("autostart")
      .then(setStart)
      .catch(() => setFailed(true));
  }, []);
  return (
    <>
      <h2>{folder ? "Configuração do projeto" : "Configuração global"}</h2>
      <p>
        {folder ||
          "Escolha um projeto no seletor para consultar seus valores efetivos e editar o arquivo local."}
      </p>
      {folder && !runId ? (
        <p>Projeto indisponível. Atualize a conexão.</p>
      ) : (
        <Editor key={runId || "global"} runId={runId} />
      )}
      <h2>Desktop</h2>
      <button
        aria-pressed={notifications}
        onClick={() => setNotifications(!notifications)}
      >
        Notificações de novas pendências ·{" "}
        {notifications ? "Ativadas" : "Desativadas"}
      </button>
      <button
        aria-pressed={!!start}
        disabled={start === undefined}
        onClick={() =>
          invoke<boolean>("autostart", { enabled: !start })
            .then((v) => {
              setStart(v);
              setFailed(false);
            })
            .catch(() => setFailed(true))
        }
      >
        Abrir com o sistema · {start ? "Ativado" : "Desativado"}
      </button>
      {failed && (
        <p>O sistema não permitiu configurar a inicialização automática.</p>
      )}
      <p>
        Abrir a central preserva as pausas. Os avisos dependem da permissão do
        sistema.
      </p>
      <StorageOverview />
    </>
  );
}
