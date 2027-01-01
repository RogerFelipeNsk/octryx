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
    </>
  );
}
