import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { Channel, invoke, isTauri } from "@tauri-apps/api/core";
import {
  Activity,
  Archive,
  CirclePause,
  FolderGit2,
  Radio,
  RefreshCw,
  Search,
  Users,
} from "lucide-react";
import { version } from "../package.json";
import "./style.css";

const labels = {
  ACTIVE: "Ativa",
  PAUSING: "Pausando",
  PAUSED: "Pausada",
  RESUMING: "Retomando",
  ENDING: "Encerrando",
  ENDED: "Encerrada",
};
import { Inbox, ChevronRight } from "lucide-react";
import {
  type Board,
  type Row,
  alerts,
  AgentInfo,
  TaskInfo,
  RequestInfo,
  project,
} from "./board";
const errors: Record<string, string> = {
  changed: "A execução mudou durante a leitura. Atualizando…",
  offline:
    "Confira se o octryxd está em execução e se o diretório de dados é o mesmo da CLI.",
  protocol:
    "Confira a compatibilidade do daemon com run.list e events.subscribe.",
  directory:
    "Verifique o caminho de OCTRYX_DATA_DIR e o limite do socket local.",
  timeout: "O daemon demorou a responder. Verifique se ele está disponível.",
};

function useRuns(notifications: boolean) {
  const [rows, setRows] = useState<Board>();
  const [error, setError] = useState("");
  const [attempt, setAttempt] = useState(0);
  const [updated, setUpdated] = useState("");
  const [connected, setConnected] = useState(false);
  useEffect(() => {
    let active = true;
    let timer: number | undefined;
    let delay = 2000;
    async function subscribe() {
      if (!isTauri()) {
        setError(
          "Abra esta tela no aplicativo Octryx Desktop para acessar o daemon local.",
        );
        return;
      }
      const updates = new Channel<Board>();
      updates.onmessage = (next) => {
        if (!active) return;
        setRows(next);
        setConnected(true);
        setError("");
        setUpdated(new Date().toLocaleTimeString("pt-BR"));
        delay = 2000;
      };
      try {
        await invoke("watch", { updates, notifications });
      } catch (cause) {
        if (!active) return;
        setConnected(false);
        setError(
          errors[String(cause)] ?? "Não foi possível abrir a conexão local.",
        );
        timer = window.setTimeout(subscribe, delay);
        delay = Math.min(delay * 2, 30000);
      }
    }
    void subscribe();
    return () => {
      active = false;
      clearTimeout(timer);
    };
  }, [attempt, notifications]);
  return {
    rows,
    error,
    updated,
    connected,
    retry: () => {
      setError("");
      setConnected(false);
      setAttempt((n) => n + 1);
    },
  };
}

import { Settings } from "./settings";
import { Intake } from "./intake";
import { Delivery } from "./delivery";
import { Settings2, ClipboardList, Workflow, Moon, Sun } from "lucide-react";
const groups = [
  { title: "Fila", icon: Inbox },
  { title: "Equipe", icon: Activity },
  { title: "Pausadas", icon: CirclePause },
  { title: "Histórico", icon: Archive },
  { title: "Configurações", icon: Settings2 },
  { title: "Tarefas", icon: ClipboardList },
  { title: "Esteira", icon: Workflow },
];
// A Esteira abre o app e vem primeiro. Os índices identificam cada tela.
const order = [6, 5, 0, 1, 2, 3, 4];
const light = localStorage.getItem("octryx-theme") !== "dark";
document.documentElement.dataset.theme = light ? "light" : "dark";
import { Confirmation, PauseInfo, expired, type Review } from "./actions";
function RunDetails({
  run: r,
  open,
  connected,
}: {
  run: Row;
  open: (v: Review) => void;
  connected: boolean;
}) {
  return (
    <details>
      <summary>
        <FolderGit2 size={19} />
        <div>
          <b>{project(r.path)}</b>
          <small>{r.path}</small>
        </div>
        <span>
          <Users size={15} />
          {r.agents.length}
        </span>
        <span className={r.status}>{labels[r.status]}</span>
      </summary>
      <div className="detail">
        {r.status === "PAUSED" ? (
          <>
            <PauseInfo run={r} />
            <button
              className="primary"
              disabled={!r.paused_at || !connected}
              onClick={() => open({ run: r })}
            >
              Revisar pausa
            </button>
          </>
        ) : (
          <>
            {r.path}
            <code>{r.id}</code>
          </>
        )}
        {r.agents.map((a) => (
          <AgentInfo key={a.id} agent={a} tasks={r.tasks} />
        ))}
        {r.tasks.map((t) => (
          <TaskInfo key={t.id} task={t} />
        ))}
      </div>
    </details>
  );
}
function App() {
  const [notifications, setNotifications] = useState(
    () => localStorage.getItem("octryx-notices") === "on",
  );
  const { rows, error, updated, connected, retry } = useRuns(notifications);
  const [review, open] = useState<Review>();
  const [message, report] = useState("");
  const [history, record] = useState<string[]>([]);
  function finish(msg: string, confirmed: boolean) {
    open(undefined);
    report(msg);
    if (confirmed)
      record((h) =>
        [new Date().toLocaleTimeString("pt-BR") + " · " + msg, ...h].slice(
          0,
          100,
        ),
      );
    retry();
  }
  const [tab, setTab] = useState(6);
  const [dark, setDark] = useState(!light);
  useEffect(() => {
    const theme = dark ? "dark" : "light";
    document.documentElement.dataset.theme = theme;
    localStorage.setItem("octryx-theme", theme);
  }, [dark]);
  const [query, setQuery] = useState("");
  const [folder, setFolder] = useState("");
  const [known, setKnown] = useState<[string, string][]>([]);
  useEffect(() => {
    if (tab === 5 || tab === 6)
      void invoke<[string, string][]>("board_projects")
        .then(setKnown)
        .catch(() => setKnown([]));
  }, [tab]);
  useEffect(() => {
    const show = () => {
      open(undefined);
      setTab(0);
      setQuery("");
      setFolder("");
      retry();
    };
    window.addEventListener("octryx-queue", show);
    return () => window.removeEventListener("octryx-queue", show);
  }, [retry]);
  // Trocar de projeto remonta a Esteira, e a execução escolhida precisa continuar.
  const [rid, pick] = useState("");
  const all = rows || { runs: [], approvals: [] };
  const pending = alerts(all);
  const paths = [
    ...new Set(
      [
        ...all.runs.map((r) => r.path),
        ...(tab === 5 || tab === 6 ? known.map(([p]) => p) : []),
        ...pending.map((a) => a.path),
        folder,
      ].filter(Boolean),
    ),
  ].sort();
  const runs = all.runs.filter((r) => !folder || r.path === folder);
  const queue = pending.filter((a) => !folder || a.path === folder);
  const lists = [
    [],
    runs.filter((r) => !["PAUSED", "ENDED"].includes(r.status)),
    runs.filter((r) => r.status === "PAUSED"),
    runs.filter((r) => r.status === "ENDED"),
  ];
  const match = (text: string) =>
    text.toLowerCase().includes(query.trim().toLowerCase());
  const visible = (lists[tab] || []).filter((r) =>
    match(
      [
        r.path,
        r.id,
        ...r.agents.map((a) => a.id),
        ...r.tasks.map((t) => t.id),
      ].join(" "),
    ),
  );
  const notices = queue.filter((a) =>
    match([a.title, a.subtitle, a.path, a.key].join(" ")),
  );
  return (
    <div className="shell">
      <div className="topbar">
        <div className="brand" title={"Octryx Desktop " + version}>
          <div className="art" />
          Octryx
        </div>
        <nav aria-label="Central">
          {order.map((i) => {
            const { title, icon: Icon } = groups[i];
            const total = i === 0 ? queue.length : i < 4 ? lists[i].length : 0;
            return (
              <button
                key={title}
                aria-pressed={tab === i}
                onClick={() => {
                  setTab(i);
                  setQuery("");
                }}
              >
                <Icon size={16} />
                {title}
                {i < 4 && (
                  <span data-alert={i === 0 && total > 0}>
                    {rows ? total : "—"}
                  </span>
                )}
              </button>
            );
          })}
        </nav>
        <span className={connected ? "live" : "link"} role="status">
          <Radio size={16} />
          {connected ? "Conectado" : error ? "Sem conexão" : "Conectando…"}
        </span>
        <button className="refresh" aria-label="Reconectar" onClick={retry}>
          <RefreshCw size={16} />
        </button>
        <button
          className="refresh"
          aria-label={dark ? "Usar tema claro" : "Usar tema escuro"}
          onClick={() => setDark(!dark)}
        >
          {dark ? <Sun size={16} /> : <Moon size={16} />}
        </button>
      </div>
      <main>
        {tab !== 6 && (
          <header>
            <h1>{groups[tab].title}</h1>
          </header>
        )}
        {error && (
          <section role="alert">
            <strong>
              {rows ? "Dados desatualizados" : "Daemon indisponível"}
            </strong>
            <p>{error}</p>
            <button onClick={retry}>Tentar novamente</button>
          </section>
        )}
        {review && (
          <Confirmation
            review={review}
            board={all}
            connected={connected}
            close={() => open(undefined)}
            finish={finish}
          />
        )}
        {message && (
          <section role="status">
            {message}
            <button onClick={() => report("")}>Dispensar</button>
          </section>
        )}
        {tab === 3 && history.length > 0 && (
          <>
            <h2>Decisões nesta janela</h2>
            <p>Uma aprovação não comprova a execução do comando.</p>
            {history.map((m, i) => (
              <code key={i}>{m}</code>
            ))}
          </>
        )}
        {tab !== 6 && (
        <div className="filters">
          <select
            aria-label="Projeto"
            value={folder}
            onChange={(e) => setFolder(e.target.value)}
          >
            <option value="">Todos os projetos</option>
            {paths.map((p) => (
              <option key={p} value={p}>
                {project(p)} · {p}
              </option>
            ))}
          </select>
          {tab !== 4 && (
            <label>
              <Search size={17} />
              <input
                type="search"
                placeholder="Buscar por nome ou ID"
                aria-label="Buscar"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
              />
            </label>
          )}
        </div>
        )}
        {tab === 6 ? (
          <Delivery
            key={folder}
            folder={folder || (paths.length === 1 ? paths[0] : "")}
            setFolder={setFolder}
            paths={paths}
            setQuery={setQuery}
            openQueue={() => {
              setTab(0);
              setQuery("");
            }}
            decide={(request) => open({ request, late: expired(request) })}
            rid={rid}
            pick={pick}
            known={known}
            runs={runs}
            query={query}
            snapshot={rows}
            connected={connected}
          />
        ) : tab === 5 ? (
          <Intake
            runs={
              connected
                ? runs.filter((r) => r.status === "ACTIVE").map((r) => r.id)
                : []
            }
            key={folder}
            folder={folder}
            query={query}
            providers={known.filter(([p]) => p === folder).map(([, v]) => v)}
          />
        ) : tab === 4 ? (
          <Settings
            folder={folder}
            runId={folder && connected ? runs[0]?.id : undefined}
            notifications={notifications}
            setNotifications={(v) => {
              localStorage.setItem("octryx-notices", v ? "on" : "off");
              setNotifications(v);
            }}
          />
        ) : (
          <>
            <div className="heading">
              <h2>
                {
                  [
                    "Intervenções",
                    "Execuções em curso",
                    "Execuções pausadas",
                    "Execuções encerradas",
                  ][tab]
                }
              </h2>
              {updated && <small>Leitura às {updated}</small>}
            </div>
            {tab === 0
              ? notices.map((a) => (
                  <details key={a.key}>
                    <summary className="alertrow">
                      <Inbox size={18} />
                      <div>
                        <b>
                          {a.title} · {project(a.path)}
                        </b>
                        <small>{a.subtitle}</small>
                      </div>
                      <ChevronRight size={16} />
                    </summary>
                    <div className="detail">
                      {a.path}
                      {a.approval && (
                        <>
                          <RequestInfo request={a.approval} />
                          <button
                            className="primary"
                            disabled={!connected}
                            onClick={() =>
                              open({
                                request: a.approval!,
                                late: expired(a.approval!),
                              })
                            }
                          >
                            Revisar decisão
                          </button>
                        </>
                      )}
                      {a.agent && <AgentInfo agent={a.agent} />}
                      {a.task && <TaskInfo task={a.task} />}
                    </div>
                  </details>
                ))
              : visible.map((r) => (
                  <RunDetails
                    key={r.id}
                    run={r}
                    open={open}
                    connected={connected}
                  />
                ))}
            {connected &&
              rows &&
              (tab === 0 ? !notices.length : !visible.length) && (
                <div className="empty">
                  {query ? (
                    "Nenhum resultado para a busca."
                  ) : tab === 0 ? (
                    <>
                      <b>Nenhuma intervenção pendente</b>
                      <p>
                        Pausas ficam fora da fila até que você decida retomá-las
                        ou encerrá-las.
                      </p>
                      <button onClick={() => setTab(2)}>
                        Ver pausadas ({lists[2].length}){" "}
                        <ChevronRight size={16} />
                      </button>
                    </>
                  ) : (
                    "Nenhuma execução nesta categoria."
                  )}
                </div>
              )}
          </>
        )}{" "}
      </main>
    </div>
  );
}
createRoot(document.getElementById("root")!).render(<App />);
