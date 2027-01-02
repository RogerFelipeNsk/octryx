import { Fragment, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  AlertTriangle,
  CheckCircle2,
  Circle,
  CodeXml,
  FilePlus2,
  FolderCheck,
  ListChecks,
  RefreshCw,
  ScanEye,
  Search,
  Workflow,
} from "lucide-react";
import {
  alerts,
  states,
  project,
  type Approval,
  type Row,
  type Board,
} from "./board";
import { Intake, type Check } from "./intake";
import {
  Timeline,
  place,
  proofOf,
  span,
  stages,
  zoneName,
  type Place,
  type TaskNode,
  type Zone,
} from "./flow";
import { Criteria, Proofs } from "./evidence";
import { Halt, Live, moodOf, roleName, stopsOf } from "./live";
import { Octopus, type Arm } from "./octopus";
import "./delivery.css";

type Plan = {
  delivery_id?: string | null;
  usage?: {
    sessions: number;
    with_tokens: number;
    with_credits: number;
    uncached_tokens: number | null;
    credits_milli: number | null;
    token_budget: number | null;
  };
  run: string;
  status: string;
  nodes: TaskNode[];
};
const events: Record<string, string> = {
  created: "Tarefa criada",
  assigned: "Worker atribuído",
  started: "Implementação iniciada",
  submitted: "Alteração enviada",
  checking: "Testes em andamento",
  "checks.passed": "Testes aprovados",
  "checks.failed": "Testes falharam",
  approved: "Revisão aprovada",
  changes_requested: "Correção solicitada",
  blocked: "Tarefa bloqueada",
  escalated: "Tarefa escalada",
  cancelled: "Tarefa cancelada",
  resumed: "Trabalho retomado",
};
const bad = ["checks.failed", "changes_requested", "blocked", "escalated"];
const signs: Record<string, typeof Circle> = {
  created: FilePlus2,
  started: CodeXml,
  submitted: ListChecks,
  "checks.passed": CheckCircle2,
  approved: ScanEye,
};
const time = (at: string) =>
  new Date(at).toLocaleTimeString("pt-BR", {
    hour: "2-digit",
    minute: "2-digit",
  });
const resting = ["PAUSED", "ENDED"];
// O daemon lista as pausadas primeiro. Aqui interessa o que está rodando.
function prefer(runs: Row[]) {
  const score = (r: Row) =>
    (resting.includes(r.status) ? 0 : 2) + (r.agents.length ? 1 : 0);
  return [...runs].sort((a, b) => score(b) - score(a));
}
// Um polvo tem oito braços. Passando disso, o último abre o próximo grupo.
const ARMS = 8;
const MORE = "\0mais";
function groups(nodes: TaskNode[], at: (t: TaskNode) => Place) {
  if (nodes.length <= ARMS) return [nodes];
  const rank = (t: TaskNode) => {
    const p = at(t);
    return p.halted ? 0 : p.state === "warn" ? 1 : p.state === "now" ? 2
      : p.zone === "ready" ? 3 : p.cancelled ? 6 : p.state === "todo" ? 4 : 5;
  };
  const sorted = [...nodes].sort((a, b) => rank(a) - rank(b));
  const list: TaskNode[][] = [];
  for (let i = 0; i < sorted.length; i += ARMS - 1)
    list.push(sorted.slice(i, i + ARMS - 1));
  return list;
}
// Uma frase no lugar de vários números soltos.
function Summary({ places, live }: { places: Place[]; live: boolean }) {
  const n = (f: (p: Place) => boolean) => places.filter(f).length;
  const busy = n((p) => p.state === "now" || (!!p.back && p.stage === "now"));
  const ready = n((p) => p.zone === "ready");
  const merged = n((p) => p.zone === "merged");
  const parts = (
    [
      [n((p) => !!p.halted), "warn", "parada", "paradas"],
      [n((p) => !!p.back && !p.halted), "warn", "em correção", "em correção"],
      [n((p) => p.zone === "build" && p.state === "now"), "now", "em construção", "em construção"],
      [n((p) => p.zone === "test" && p.state === "now"), "now", "em teste", "em teste"],
      [n((p) => p.zone === "review" && p.state === "now"), "now", "em revisão", "em revisão"],
      [n((p) => p.state === "warn" && !p.halted && !p.back), "warn", "sem prova válida", "sem prova válida"],
      [n((p) => p.state === "todo" && p.zone !== "queue" && !p.cancelled), "todo", "interrompida", "interrompidas"],
      [n((p) => p.zone === "queue" && !p.cancelled), "todo", "na fila", "na fila"],
      [ready, "done", "pronta para integrar", "prontas para integrar"],
      [merged, "done", "integrada", "integradas"],
      [n((p) => !!p.cancelled), "todo", "cancelada", "canceladas"],
    ] as const
  ).filter(([total]) => total > 0);
  return (
    <h2>
      {!places.length
        ? "Aguardando a primeira tarefa."
        : busy
          ? busy + (busy > 1 ? " tarefas em andamento. " : " tarefa em andamento. ")
          : live
            ? "Nenhuma tarefa em andamento. "
            : "Execução sem trabalho agora. "}
      {parts.map(([total, state, one, more], i) => (
        <Fragment key={one}>
          {i > 0 && (i === parts.length - 1 ? " e " : ", ")}
          <em data-state={state}>
            {total} {total > 1 ? more : one}
          </em>
        </Fragment>
      ))}
      {parts.length > 0 && "."}
    </h2>
  );
}
function Graph({
  nodes,
  selected,
  choose,
}: {
  nodes: TaskNode[];
  selected?: TaskNode;
  choose: (t: TaskNode) => void;
}) {
  const positions = new Map<string, { x: number; y: number }>();
  const heights: number[] = [];
  // A criação ordena as dependências antes do consumidor.
  for (const n of nodes) {
    const col = n.depends_on.reduce(
      (max, id) => Math.max(max, 1 + (positions.get(id)?.x ?? -1)),
      0,
    );
    const y = heights[col] ?? 0;
    heights[col] = y + 1;
    positions.set(n.id, { x: col, y });
  }
  const width = heights.length * 258 - 48,
    height = Math.max(...heights) * 100 - 12;
  return (
    <div className="diagram">
      <div style={{ width, height, position: "relative" }}>
        <svg aria-hidden width={width} height={height}>
          {nodes.flatMap((t) =>
            t.depends_on.map((id) => {
              const a = positions.get(id),
                b = positions.get(t.id);
              if (!a || !b) return null;
              const x = a.x * 258 + 210,
                y = a.y * 100 + 44,
                end = b.x * 258,
                to = b.y * 100 + 44;
              return (
                <path
                  key={JSON.stringify([id, t.id])}
                  d={`M${x} ${y} C${x + 28} ${y} ${end - 28} ${to} ${end} ${to} m-6 -4 l6 4 -6 4`}
                  fill="none"
                  data-on={selected?.id === id || selected === t}
                  strokeWidth="1.6"
                />
              );
            }),
          )}
        </svg>
        {nodes.map((t) => {
          const { x, y } = positions.get(t.id)!;
          return (
            <button
              key={t.id}
              className="node"
              style={{ left: x * 258, top: y * 100 }}
              aria-pressed={selected === t}
              onClick={() => choose(t)}
              title={t.goal}
            >
              <small>{t.id}</small>
              <b>{t.goal}</b>
              <em className={t.wait ? "waiting" : t.ready ? "proved" : ""}>
                {t.wait ? "Em espera" : states[t.status] || t.status}
              </em>
            </button>
          );
        })}
      </div>
    </div>
  );
}
export function Delivery({
  folder,
  setFolder,
  paths,
  known,
  runs: all,
  query,
  setQuery,
  snapshot,
  connected,
  openQueue,
  decide,
  rid,
  pick,
}: {
  folder: string;
  setFolder: (folder: string) => void;
  paths: string[];
  known: [string, string][];
  runs: Row[];
  query: string;
  setQuery: (query: string) => void;
  snapshot?: Board;
  connected: boolean;
  openQueue: () => void;
  decide: (a: Approval) => void;
  rid: string;
  pick: (run: string) => void;
}) {
  const runs = prefer(all);
  const run = runs.find((r) => r.id === rid) ?? runs[0];
  const id = run?.id;
  const [scope, setScope] = useState({ run: "", delivery: "" });
  const delivery = scope.run === id ? scope.delivery : "";
  const [draft, setDraft] = useState("");
  const [plan, setPlan] = useState<Plan>();
  const [error, fail] = useState("");
  const [attempt, retry] = useState(0);
  const [tid, select] = useState("");
  const [picked, enter] = useState<Zone>();
  const [item, choose] = useState(0);
  const [page, turn] = useState(0);
  const [now, tick] = useState(Date.now);
  const [read, mark] = useState(now);
  useEffect(() => {
    const timer = setInterval(() => tick(Date.now()), 10000);
    return () => clearInterval(timer);
  }, []);
  useEffect(() => {
    mark(Date.now());
    tick(Date.now());
  }, [snapshot]);
  useEffect(() => {
    if (!id || !connected) return;
    let active = true;
    invoke<Plan>("delivery", { run: id, deliveryId: delivery || null })
      .then((p) => {
        if (
          !p ||
          p.run !== id ||
          (p.delivery_id ?? "") !== delivery ||
          !Array.isArray(p.nodes)
        )
          throw Error("Plano inválido");
        if (active) {
          setPlan(p);
          fail("");
        }
      })
      .catch(() => {
        if (active) {
          setPlan(undefined);
          fail(
            "Não foi possível ler o plano. Este daemon pode ser anterior ao 0.11. Confira a versão dele e a pasta de dados, e tente de novo.",
          );
        }
      });
    return () => {
      active = false;
    };
  }, [id, delivery, snapshot, connected, attempt]);
  const root = folder || run?.path || "";
  const [panel, open] = useState<"task" | "repo" | "flow" | null>(null);
  const [scan, update] = useState(0);
  const [result, record] = useState<{
    root: string;
    checks?: Check[];
    failed?: boolean;
  }>();
  const checks = result?.root === root ? result?.checks : undefined;
  const missing = checks?.filter((c) => c.estado === "bloqueado") ?? [];
  const scanAgain = () => {
    record(undefined);
    update((n) => n + 1);
  };
  useEffect(() => {
    if (!root) return;
    let active = true;
    invoke<Check[]>("prerequisites", { folder: root })
      .then((checks) => {
        if (!Array.isArray(checks) || !checks.length) throw Error();
        if (active) record({ root, checks });
      })
      .catch(() => {
        if (active) record({ root, failed: true });
      });
    return () => {
      active = false;
    };
  }, [root, scan]);
  const current =
    plan?.run === id && (plan?.delivery_id ?? "") === delivery
      ? plan
      : undefined;
  function showScope(value: string) {
    if (!id) return;
    setScope({ run: id, delivery: value });
    setDraft(value);
    select("");
    enter(undefined);
    fail("");
    open("flow");
  }
  const nodes = current?.nodes ?? [];
  const matches = nodes.filter((n) =>
    [n.id, n.goal, n.delivery_id, n.run_id, ...n.resources, ...n.paths]
      .join(" ")
      .toLowerCase()
      .includes(query.trim().toLowerCase()),
  );
  const running = connected && run?.status === "ACTIVE";
  const spot = (t: TaskNode) => place(t, running, now);
  const task = nodes.find((t) => t.id === tid);
  const agents = (connected ? (run?.agents ?? []) : []).filter(
    (a) => a.state.state !== "exited",
  );
  const stops = stopsOf(agents, snapshot?.approvals ?? []);
  const asks = (t: TaskNode) => stops.filter((s) => s.task === t.id);
  const mine = task ? asks(task) : [];
  const crew = task ? agents.filter((a) => a.task_id === task.id) : [];
  const here = task && spot(task);
  const steps = task && here ? stages(task, here, now) : [];
  // Uma correção pode recuar a tarefa para antes da etapa que estava aberta.
  const zone = steps.find((x) => x.zone === picked && x.open)?.zone;
  const goto = (id: string, to?: Zone, proof = 0) => {
    select(id);
    enter(to);
    choose(proof);
  };
  const pages = groups(matches, spot);
  const shown = task
    ? Math.max(0, pages.findIndex((p) => p.includes(task)))
    : page % pages.length;
  // Busca e página não escondem a tarefa aberta.
  const held =
    task && !pages[shown].includes(task) ? [task] : pages[shown];
  const arms: Arm[] = held.map((t) => {
    const p = spot(t);
    const stuck = asks(t).length > 0;
    return {
      id: t.id,
      name: t.id,
      text: stuck ? "Espera você" : p.text,
      since: stuck ? "" : p.since,
      state: stuck ? "warn" : p.state,
      asks: stuck,
      stages: stages(t, p, now).map((x) => x.state),
      live: running && p.stage === "now" && !stuck,
    };
  });
  const hidden = matches.length - held.length;
  if (pages.length > 1 && hidden > 0 && held === pages[shown])
    arms.push({
      id: MORE,
      name: `Mais ${hidden} tarefas`,
      text: "Ver as próximas",
      since: "",
      state: "todo",
      stages: [],
      live: false,
    });
  useEffect(() => {
    if (!task) return;
    const up = (e: KeyboardEvent) => {
      const typing = (e.target as HTMLElement).closest?.(
        "input, textarea, select, dialog",
      );
      if (e.key !== "Escape" || typing || document.querySelector("dialog[open]"))
        return;
      if (zone) enter(undefined);
      else select("");
    };
    window.addEventListener("keydown", up);
    return () => window.removeEventListener("keydown", up);
  }, [task?.id, zone]);
  const activePanel = panel ?? (run ? "flow" : "task");
  const lead = agents.find((a) => a.role.toLowerCase() === "lead");
  const quiet = lead?.activity?.signal_age_ms ?? lead?.activity?.pty_age_ms;
  const signal = quiet == null ? undefined : quiet + Math.max(0, now - read);
  const feed = (list: TaskNode[]) =>
    list
      .flatMap((t) =>
        t.history.map((e, i) => ({ ...e, task: t.id, before: t.history[i + 1] })),
      )
      // Atribuir e iniciar, ou falhar e retomar, acontecem no mesmo instante.
      .filter(
        (e) =>
          !["assigned", "checking"].includes(e.kind) &&
          !(e.kind === "resumed" && bad.includes(e.before?.kind ?? "")),
      )
      .sort((a, b) => Date.parse(b.at) - Date.parse(a.at));
  // Correção em andamento é do orquestrador. Só bloqueio e escalada vão para a Fila.
  const halted = nodes.filter((n) => spot(n).halted).length;
  const total = stops.length;
  const waiting = total
    ? total + (total > 1 ? " pedidos esperam você" : " pedido espera você")
    : halted
      ? halted + (halted > 1 ? " tarefas paradas esperam você" : " tarefa parada espera você")
      : "";
  // Leva ao braço que parou. Sem pedido em um braço, a Fila tem o resto.
  const attend = () => {
    const owner = nodes.find((t) => asks(t).length);
    if (owner) goto(owner.id);
    else openQueue();
  };
  const scopes = [...new Set(nodes.map((n) => n.delivery_id).filter(Boolean))];
  // A mesma conta da Fila, por execução e por projeto.
  const queued = new Map<string, number>();
  for (const r of connected ? (snapshot?.runs ?? []) : []) {
    const own = snapshot!.approvals.filter((a) =>
      r.agents.some((s) => s.id === a.session_id),
    );
    const n = alerts({ runs: [r], approvals: own }).length;
    if (!n) continue;
    queued.set(r.id, n);
    queued.set(r.path, n + (queued.get(r.path) ?? 0));
  }
  const flag = (key: string) => (queued.has(key) ? `⚠ ${queued.get(key)} · ` : "");
  const others = (snapshot?.runs ?? []).filter((r) => queued.has(r.id) && r.id !== id);
  const show = (r: string) => {
    pick(r);
    setDraft("");
    setScope({ run: "", delivery: "" });
    select("");
    enter(undefined);
    fail("");
  };
  const views = [
    ["flow", "Fluxo", Workflow],
    ["repo", "Repositório", FolderCheck],
    ["task", "Nova tarefa", FilePlus2],
  ] as const;
  return (
    <div className="pipeline">
      <div className="title">
        <h1>{root ? project(root) : "Esteira"}</h1>
        {runs.length > 0 && (
          <select
            aria-label="Execução da esteira"
            value={id}
            data-held={runs.some((r) => queued.has(r.id))}
            onChange={(e) => show(e.target.value)}
          >
            {runs.map((r) => (
              <option value={r.id} key={r.id}>
                {flag(r.id)}
                {labels[r.status]}, {project(r.path)} ({r.id.slice(-6)})
              </option>
            ))}
          </select>
        )}
        <select
          aria-label="Projeto"
          value={folder}
          data-held={paths.some((p) => queued.has(p))}
          onChange={(e) => setFolder(e.target.value)}
        >
          <option value="">Todos os projetos</option>
          {paths.map((p) => (
            <option key={p} value={p}>
              {flag(p)}
              {project(p)} ({p})
            </option>
          ))}
        </select>
        <div className="launch">
          {views.map(([key, name, Icon]) => (
            <button
              key={key}
              aria-label={name}
              aria-pressed={activePanel === key}
              disabled={!root}
              onClick={() => open(key)}
            >
              <Icon size={16} />
              {name}
              {key === "repo" && missing.length > 0 && (
                <em title="Requisitos que bloqueiam o início">
                  {missing.length}
                </em>
              )}
            </button>
          ))}
        </div>
      </div>
      {others.length > 0 && (
        <div className="elsewhere" role="status">
          {others.slice(0, 4).map((r) => (
            <button
              key={r.id}
              onClick={() => {
                show(r.id);
                open("flow");
                if (folder && folder !== r.path) setFolder(r.path);
              }}
            >
              <AlertTriangle size={14} />
              <b>{project(r.path)}</b> ({r.id.slice(-6)}),{" "}
              {queued.get(r.id)}{" "}
              {queued.get(r.id)! > 1 ? "esperam você" : "espera você"}
            </button>
          ))}
          {others.length > 4 && (
            <small>e mais {others.length - 4} no seletor de execuções</small>
          )}
        </div>
      )}
      {!root && (
        <p>
          Selecione um projeto acima. Para cadastrar uma pasta antes da primeira
          execução, rode <code>octryx board listar</code> na raiz do repositório.
        </p>
      )}
      {root && activePanel === "repo" && (
        <div className="card padded">
          <h2>Preparação do repositório</h2>
          <p>{root}</p>
          {checks?.map((c) => (
            <div className="requirement" key={c.item}>
              <b>
                {c.item} · {c.estado}
              </b>
              <p>{c.evidencia || c.proximo}</p>
            </div>
          ))}
          {!checks && (
            <p>{result?.failed ? "Falha ao ler o projeto." : "Validando…"}</p>
          )}
          <p>
            A leitura identifica referências locais. Nenhum comando encontrado
            foi executado.
          </p>
          <button className="link" onClick={scanAgain}>
            Validar novamente
          </button>
        </div>
      )}
      {root && (
        <div hidden={activePanel !== "task"}>
          {(activePanel === "task" || panel !== null) && (
            <Intake
              key={root}
              checks={checks}
              refresh={scanAgain}
              sent={(key, runId, named) => {
                setScope({ run: runId, delivery: named });
                setDraft(named);
                select(key);
                pick(runId);
                enter(undefined);
                retry((a) => a + 1);
                open("flow");
              }}
              folder={root}
              query={query}
              providers={known.filter(([p]) => p === root).map(([, v]) => v)}
              runs={
                connected
                  ? runs
                      .filter((r) => r.path === root && r.status === "ACTIVE")
                      .map((r) => r.id)
                  : []
              }
            />
          )}
        </div>
      )}
      {root && activePanel === "flow" && !run && (
        <p>Abra uma execução neste projeto para delegar a tarefa validada.</p>
      )}
      {root && activePanel === "flow" && run && (
        <>
          <div className="crumbs">
            {task ? (
              <>
                <button onClick={() => goto("")}>Todas as tarefas</button>
                <span aria-hidden>›</span>
                {zone ? (
                  <>
                    <button onClick={() => goto(task.id)}>{task.id}</button>
                    <span aria-hidden>›</span>
                    <b>{zoneName[zone]}</b>
                  </>
                ) : (
                  <b>{task.id}</b>
                )}
                <small>Esc volta um nível</small>
              </>
            ) : (
              delivery && (
                <>
                  <p>
                    Entrega <b>{delivery}</b>, em todas as execuções deste
                    projeto
                  </p>
                  <button onClick={() => showScope("")}>Só esta execução</button>
                </>
              )
            )}
          </div>
          {!connected ? (
            <p className="card padded">
              Reconecte o daemon para consultar as tarefas.
            </p>
          ) : error ? (
            <p className="card padded" role="alert">
              {error}
            </p>
          ) : !current ? (
            <p className="card padded">Carregando as tarefas…</p>
          ) : (
            <>
              <div className="say">
                {task && here ? (
                  <div>
                    <h2 data-state={mine.length ? "warn" : here.state}>
                      {mine.length
                        ? "Espera você"
                        : here.text + here.since}
                    </h2>
                    <p>{task.goal}</p>
                  </div>
                ) : (
                  <Summary places={nodes.map(spot)} live={running} />
                )}
                {task && here?.back && zone !== here.back ? (
                  <button
                    className="turn"
                    onClick={() => goto(task.id, here.back)}
                  >
                    Ver por que falhou
                  </button>
                ) : (
                  waiting &&
                  !mine.length && (
                    <button className="turn" onClick={attend}>
                      <AlertTriangle size={16} />
                      {waiting}
                    </button>
                  )
                )}
              </div>
              <div className="reach">
                <Octopus
                  arms={arms}
                  busy={arms.some((a) => a.live) || lead?.state.state === "busy"}
                  title={
                    !running
                      ? "Execução " + labels[run.status].toLowerCase()
                      : lead
                        ? lead.profile +
                          ", " +
                          (
                            states[lead.state.state] || lead.state.state
                          ).toLowerCase()
                        : "Sem orquestrador aberto"
                  }
                  open={task?.id}
                  stages={steps}
                  zone={zone}
                  openArm={(id) =>
                    id === MORE ? turn(shown + 1) : goto(id)
                  }
                  openStage={(to) => goto(tid, to)}
                />
                <div className="legend">
                  {task ? (
                    <small>
                      Cada ventosa é uma etapa. Clique para ver o que há dentro.
                      Rodada {Math.max(1, task.rounds_total)} de{" "}
                      {task.limits.max_rounds}.
                    </small>
                  ) : nodes.length ? (
                    <>
                      <small>
                        Cada braço segura uma tarefa, e cada ventosa é uma etapa
                      </small>
                      {(
                        [
                          ["done", "Concluída"],
                          ["now", "Em curso"],
                          ["warn", "Falhou"],
                          ["todo", "Pendente"],
                        ] as const
                      ).map(([state, name]) => (
                        <small key={state} data-state={state}>
                          <i className="dot" />
                          {name}
                        </small>
                      ))}
                    </>
                  ) : (
                    <small>
                      {delivery
                        ? "Nenhuma tarefa nesta entrega. Confira o ID e o projeto."
                        : "Os braços aparecem quando o orquestrador delegar a primeira tarefa. Você também pode criar uma em Nova tarefa."}
                    </small>
                  )}
                  {!task && nodes.length > 0 && !matches.length && (
                    <small>Nenhuma tarefa corresponde à busca</small>
                  )}
                </div>
              </div>
              {(task
                ? mine
                : stops.filter((s) => !nodes.some((t) => t.id === s.task))
              ).map((s) => (
                <Halt
                  key={s.request?.approval_id ?? s.agent.id}
                  stop={s}
                  decide={decide}
                />
              ))}
              {task && !zone && crew.length > 0 && (
                <Live
                  run={run.id}
                  agents={crew}
                  stops={stops}
                  root={task.worker?.worktree}
                  now={now}
                  read={read}
                />
              )}
              {task && here && zone ? (
                <Proofs
                  task={task}
                  run={run.id}
                  zone={zone}
                  place={here}
                  item={item}
                  choose={choose}
                />
              ) : task ? (
                <div className="columns">
                  <div className="card padded">
                    <h3>Critérios de aceite</h3>
                    <Criteria task={task} />
                  </div>
                  <div className="card padded">
                    <h3>Caminho até aqui</h3>
                    <Feed
                      list={feed([task]).reverse()}
                      gaps
                      go={(e) => goto(task.id, proofOf[e.kind] ?? "build")}
                    />
                    {delivery && task.run_id && (
                      <small>
                        Execução de origem: {task.run_id},{" "}
                        {(
                          labels[task.run_status as Row["status"]] ??
                          task.run_status ??
                          ""
                        ).toLowerCase()}
                      </small>
                    )}
                    {task.delivery_id && !delivery && (
                      <button
                        className="link"
                        onClick={() => showScope(task.delivery_id!)}
                      >
                        Abrir entrega {task.delivery_id}
                      </button>
                    )}
                  </div>
                </div>
              ) : (
                nodes.length > 0 && (
                  <>
                    <div className="card padded">
                      <h3>
                        Linha do tempo
                        <label className="find">
                          <Search size={15} />
                          <input
                            type="search"
                            aria-label="Buscar"
                            placeholder="Buscar tarefa"
                            value={query}
                            onChange={(e) => setQuery(e.target.value)}
                          />
                        </label>
                      </h3>
                      <Timeline
                        tasks={matches}
                        now={running ? now : undefined}
                        choose={(t) => goto(t.id)}
                      />
                    </div>
                    {nodes.some((n) => n.depends_on.length > 0) && (
                      <div className="card padded">
                        <h3>Ordem e dependências</h3>
                        <Graph nodes={matches} choose={(t) => goto(t.id)} />
                      </div>
                    )}
                  </>
                )
              )}
              {!task && (
                <div className="columns">
                  <div className="card padded">
                    <h3>
                      O que aconteceu
                      <button
                        aria-label="Atualizar plano"
                        onClick={() => retry(attempt + 1)}
                      >
                        <RefreshCw size={14} />
                      </button>
                    </h3>
                    <Feed
                      list={feed(nodes).slice(0, 8)}
                      go={(e) => goto(e.task, proofOf[e.kind] ?? "build")}
                    />
                  </div>
                  <div>
                    <div className="card padded">
                      <h3>Equipe agora</h3>
                      {agents.map((a) => (
                        <p
                          className="member"
                          key={a.id}
                          data-busy={moodOf(a, stops).state}
                        >
                          <b>{a.profile}</b>
                          <small>
                            {roleName(a.role)},{" "}
                            {a.task_id || moodOf(a, stops).text}
                            {a === lead &&
                              signal != null &&
                              `, último sinal há ${span(signal)}`}
                          </small>
                        </p>
                      ))}
                      {!agents.length && (
                        <p className="quiet">Nenhum agente aberto.</p>
                      )}
                    </div>
                    <div className="card padded">
                      <h3>Consumo da execução</h3>
                      {current.usage ? (
                        <Consumption usage={current.usage} />
                      ) : (
                        <p className="quiet">
                          O Octryx ainda não mede tokens nem contexto desta
                          execução.
                        </p>
                      )}
                    </div>
                    <div className="card padded">
                      <h3>Entregas</h3>
                      {scopes.map((name) => (
                        <button
                          key={name}
                          className="link"
                          onClick={() => showScope(name!)}
                        >
                          Abrir entrega {name}
                        </button>
                      ))}
                      <form
                        className="deliveryScope"
                        onSubmit={(e) => {
                          e.preventDefault();
                          showScope(draft.trim());
                        }}
                      >
                        <input
                          aria-label="Consultar entrega por ID"
                          value={draft}
                          maxLength={64}
                          placeholder="ID de uma entrega"
                          onChange={(e) => setDraft(e.target.value)}
                        />
                        <button type="submit" disabled={!draft.trim()}>
                          Ver entrega
                        </button>
                      </form>
                    </div>
                  </div>
                </div>
              )}
            </>
          )}
        </>
      )}
    </div>
  );
}
type Entry = TaskNode["history"][number] & { task: string };
function Feed({
  list,
  gaps,
  go,
}: {
  list: Entry[];
  gaps?: boolean;
  go: (e: Entry) => void;
}) {
  if (!list.length) return <p className="quiet">Nenhum evento ainda.</p>;
  return (
    <ol className="feed">
      {list.map((e, i) => {
        const Sign = bad.includes(e.kind)
          ? AlertTriangle
          : (signs[e.kind] ?? Circle);
        const gap = i
          ? Date.parse(e.at) - Date.parse(list[i - 1].at)
          : undefined;
        return (
          <li key={e.task + e.kind + e.at}>
            <button
              data-state={
                bad.includes(e.kind)
                  ? "warn"
                  : ["approved", "checks.passed"].includes(e.kind)
                    ? "done"
                    : "todo"
              }
              onClick={() => go(e)}
            >
              <Sign size={15} />
              <b>{events[e.kind] ?? e.kind}</b>
              <small title={e.task}>
                {!gaps ? e.task : gap ? "após " + span(gap) : ""}
              </small>
              <time>{time(e.at)}</time>
            </button>
          </li>
        );
      })}
    </ol>
  );
}
const labels: Record<Row["status"], string> = {
  ACTIVE: "Ativa",
  PAUSING: "Pausando",
  PAUSED: "Pausada",
  RESUMING: "Retomando",
  ENDING: "Encerrando",
  ENDED: "Encerrada",
};

function Consumption({ usage: u }: { usage: NonNullable<Plan["usage"]> }) {
  const measured = u.uncached_tokens != null;
  return (
    <>
      {measured && u.token_budget != null && u.token_budget > 0 && (
        <progress
          aria-label="Orçamento de tokens"
          value={u.uncached_tokens ?? 0}
          max={u.token_budget}
        />
      )}
      <p>
        {measured
          ? u.uncached_tokens?.toLocaleString("pt-BR") + " tokens sem cache"
          : "Tokens não informados"}
        {u.token_budget != null &&
          " · limite " + u.token_budget.toLocaleString("pt-BR")}
        <small>
          {u.with_tokens}/{u.sessions} sessões com tokens
        </small>
      </p>
      <p>
        {u.credits_milli != null
          ? (u.credits_milli / 1000).toLocaleString("pt-BR", {
              maximumFractionDigits: 3,
            }) + " créditos"
          : "Créditos não informados"}
        <small>
          {u.with_credits}/{u.sessions} sessões com créditos
        </small>
      </p>
    </>
  );
}
