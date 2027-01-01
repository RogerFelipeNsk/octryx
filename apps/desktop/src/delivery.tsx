import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  GitBranch,
  CodeXml,
  ListChecks,
  ScanEye,
  PackageCheck,
  RefreshCw,
} from "lucide-react";
import { states, project, type Row, type Board } from "./board";
import { Intake, type Check } from "./intake";
import {
  FilePlus2,
  FolderCheck,
  CheckCircle2,
  Circle,
  AlertTriangle,
  ArrowRight,
  Activity,
  ShieldCheck,
} from "lucide-react";
import "./delivery.css";

type Node = {
  delivery_id?: string | null;
  run_id?: string;
  run_status?: string;
  id: string;
  goal: string;
  status: string;
  round: number;
  rounds_total: number;
  limits: { max_rounds: number; max_total_minutes: number };
  paths: string[];
  resources: string[];
  depends_on: string[];
  wait?: string;
  worker?: { id: string; worktree: string; profile: string };
  reserved: boolean;
  planned: boolean;
  ready: boolean;
  criteria: string[];
  base?: string;
  commit?: string;
  reviewer?: string;
  checks: number;
  issues: number[];
  history: { kind: string; at: string; round?: number }[];
};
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
  nodes: Node[];
};
const events: Record<string, string> = {
  created: "Tarefa criada",
  assigned: "Worker atribuído",
  started: "Implementação iniciada",
  submitted: "Revisão enviada",
  checking: "Verificando alterações",
  "checks.passed": "Checks aprovados",
  "checks.failed": "Falha nos checks",
  approved: "Revisão aprovada",
  changes_requested: "Correção solicitada",
  cancelled: "Tarefa cancelada",
  resumed: "Trabalho retomado",
};
const stages = [
  "Worktree",
  "Implementação",
  "Verificação",
  "Revisão",
  "Entrega",
];
const icons = [GitBranch, CodeXml, ListChecks, ScanEye, PackageCheck];
function phase(t: Node) {
  if (t.ready) return 4;
  if (t.status === "REVIEWING" || t.commit) return 3;
  if (["SUBMITTED", "CHECKING"].includes(t.status)) return 2;
  return t.base || t.round ? 1 : 0;
}
function Graph({
  nodes,
  selected,
  choose,
}: {
  nodes: Node[];
  selected: Node;
  choose: (t: Node) => void;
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
                  stroke={
                    selected.id === id || selected === t ? "#54e5f9" : "#435d77"
                  }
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
  known,
  runs,
  query,
  snapshot,
  connected,
}: {
  folder: string;
  known: [string, string][];
  runs: Row[];
  query: string;
  snapshot?: Board;
  connected: boolean;
}) {
  const [rid, pick] = useState("");
  const run = runs.find((r) => r.id === rid) ?? runs[0];
  const id = run?.id;
  const [scope, setScope] = useState({ run: "", delivery: "" });
  const delivery = scope.run === id ? scope.delivery : "";
  const [draft, setDraft] = useState("");
  const [plan, setPlan] = useState<Plan>();
  const [error, fail] = useState("");
  const [attempt, retry] = useState(0);
  const [tid, select] = useState("");
  const [step, focus] = useState<number>();
  useEffect(() => {
    if (!id || !connected) return;
    let active = true;
    invoke<Plan>("delivery", { run: id, deliveryId: delivery || null })
      .then((p) => {
        if (!p || p.run !== id || (p.delivery_id ?? "") !== delivery || !Array.isArray(p.nodes))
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
            "Não foi possível ler o plano. Confira a versão do daemon e tente novamente.",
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
  if (!root)
    return (
      <p>
        Selecione um projeto acima. Para cadastrar uma pasta antes da primeira
        execução, rode <code>octryx board listar</code> na raiz do repositório.
      </p>
    );
  const current = plan?.run === id && (plan?.delivery_id ?? "") === delivery ? plan : undefined;
  function showScope(value: string) {
    if (!id) return;
    setScope({ run: id, delivery: value });
    setDraft(value);
    select("");
    focus(undefined);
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
  const task = matches.find((t) => t.id === tid) ?? matches[0];
  const choose = (n: Node) => {
    select(n.id);
    focus(undefined);
  };
  const stage = task ? phase(task) : 0;
  const selected = step ?? stage;
  const done = nodes.filter((n) => n.ready).length;
  const activePanel =
    panel ?? (nodes.length ? "flow" : !run || current ? "task" : "flow");
  const agents = (connected ? (run?.agents ?? []) : []).filter(
    (a) => a.state.state !== "exited",
  );
  return (
    <div className="pipeline">
      <div className="launch">
        <button
          aria-pressed={activePanel === "task"}
          onClick={() => open("task")}
        >
          <FilePlus2 size={20} />
          <div>
            <b>Criar ou importar</b>
            <small>Tarefa e critérios</small>
          </div>
        </button>
        <ArrowRight size={16} />
        <button
          aria-pressed={activePanel === "repo"}
          onClick={() => open("repo")}
        >
          <FolderCheck size={20} />
          <div>
            <b>Repositório</b>
            <small className={missing.length ? "waiting" : ""}>
              {missing.length
                ? missing.length === 1
                  ? "1 bloqueio"
                  : missing.length + " bloqueios"
                : checks
                  ? "Requisitos atendidos"
                  : result?.failed
                    ? "Leitura falhou"
                    : "Validando…"}
            </small>
          </div>
        </button>
        <ArrowRight size={16} />
        <button
          aria-pressed={activePanel === "flow"}
          onClick={() => open("flow")}
        >
          <GitBranch size={20} />
          <div>
            <b>Execução</b>
            <small>
              {done}/{nodes.length} com provas
            </small>
          </div>
        </button>
      </div>
      <div className="workbench">
        <div className="canvas">
          {activePanel === "repo" && (
            <div className="details">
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
              <p>
                A leitura identifica referências locais. Nenhum comando
                encontrado foi executado.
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
                    focus(undefined);
                    retry((a) => a + 1);
                    open("flow");
                  }}
                  folder={root}
                  query={query}
                  providers={known
                    .filter(([p]) => p === root)
                    .map(([, v]) => v)}
                  runs={
                    connected
                      ? runs
                          .filter(
                            (r) => r.path === root && r.status === "ACTIVE",
                          )
                          .map((r) => r.id)
                      : []
                  }
                />
              )}
            </div>
          )}
          {activePanel === "flow" &&
            (!run ? (
              <p>
                Abra uma execução neste projeto para delegar a tarefa validada.
              </p>
            ) : (
              <>
                <div className="picker">
                  <select
                    aria-label="Execução da esteira"
                    value={id}
                    onChange={(e) => {
                      pick(e.target.value);
                      setDraft("");
                      setScope({ run: "", delivery: "" });
                      select("");
                      focus(undefined);
                      fail("");
                    }}
                  >
                    {runs.map((r) => (
                      <option value={r.id} key={r.id}>
                        {project(r.path)} · {r.id} · {r.status}
                      </option>
                    ))}
                  </select>
                  <button
                    aria-label="Atualizar plano"
                    onClick={() => retry(attempt + 1)}
                  >
                    <RefreshCw size={16} />
                  </button>
                </div>
                <form className="deliveryScope" onSubmit={(e) => {
                  e.preventDefault();
                  showScope(draft.trim());
                }}>
                  <input
                    aria-label="Consultar entrega por ID"
                    value={draft}
                    maxLength={64}
                    placeholder="ID da entrega neste projeto"
                    onChange={(e) => setDraft(e.target.value)}
                  />
                  <button type="submit" disabled={!connected || !draft.trim()}>
                    Ver entrega
                  </button>
                  {delivery && (
                    <button type="button" onClick={() => showScope("")}>Só esta execução</button>
                  )}
                </form>
                {delivery && <p>Entrega <b>{delivery}</b> · Todas as execuções deste projeto</p>}
                {!connected ? (
                  <p>Reconecte o daemon para consultar as evidências.</p>
                ) : error ? (
                  <p role="alert">{error}</p>
                ) : !current ? (
                  <p>Carregando plano…</p>
                ) : (
                  <>
                    {!task ? (
                      <p>
                        {nodes.length
                          ? "Nenhuma tarefa corresponde à busca."
                          : delivery ? "Nenhuma tarefa nesta entrega. Confira o ID e o projeto."
                          : "Clique em Criar ou importar e confirme a delegação da primeira tarefa."}
                      </p>
                    ) : (
                      <>
                        <div className="flowTitle">
                          <b>{task.goal}</b>
                          <small>Rodada {task.round}</small>
                        </div>
                        <div className="flowScroll">
                          <div className="flowMap">
                            <div className="legend">
                              {[
                                "Isolar",
                                "Construir",
                                "Provar",
                                "Entregar",
                              ].map((t) => (
                                <small key={t}>{t}</small>
                              ))}
                            </div>
                            <div className="lanes">
                              <svg
                                aria-hidden
                                viewBox="0 0 600 218"
                                preserveAspectRatio="none"
                              >
                                <path
                                  d="M90 109H180 M210 109H255 Q268 109 268 96V49 Q268 36 281 36H343 M210 109H343 M210 109H255 Q268 109 268 122V169 Q268 182 281 182H343 M391 36H453 Q465 36 465 49V96 Q465 109 478 109H533 M391 109H533 M391 182H453 Q465 182 465 169V122 Q465 109 478 109H533"
                                  fill="none"
                                  stroke="currentColor"
                                  strokeWidth="1.6"
                                />
                              </svg>
                              {[0, 1, 2, 5, 3, 4].map((i) => {
                                const Icon = icons[i] ?? ShieldCheck;
                                const label = stages[i] ?? "Escopo";
                                const passed = [
                                  !!task.base,
                                  !!task.commit,
                                  !!task.commit,
                                  !!task.reviewer,
                                  task.ready,
                                  !!task.commit,
                                ][i];
                                const value = [
                                  task.base?.slice(0, 8),
                                  task.worker?.profile ??
                                    (task.commit ? "Concluída" : undefined),
                                  task.commit
                                    ? task.checks + " comandos"
                                    : null,
                                  task.reviewer,
                                  task.ready ? "Com provas" : null,
                                  task.commit ? "Verificado" : null,
                                ][i];
                                return (
                                  <button
                                    key={i}
                                    aria-label={label}
                                    className={"gate gate" + i}
                                    data-passed={passed}
                                    aria-pressed={selected === i}
                                    onClick={() => focus(i)}
                                  >
                                    <Icon size={19} />
                                    <div>
                                      <b>{label}</b>
                                      <small>
                                        {value ||
                                          (task.wait && i === 0
                                            ? "Em espera"
                                            : stage === i &&
                                                task.reserved &&
                                                current.status === "ACTIVE"
                                              ? "Em curso"
                                              : "Pendente")}
                                      </small>
                                    </div>
                                  </button>
                                );
                              })}
                            </div>
                          </div>
                        </div>
                        <details className="plan" open={matches.length > 1}>
                          <summary>
                            Plano de execução · {matches.length} tarefas
                          </summary>
                          <Graph
                            nodes={matches}
                            selected={task}
                            choose={choose}
                          />
                        </details>
                        <div className="details">
                          <small>
                            {task.id} · {states[task.status] || task.status} ·
                            Rodada {task.rounds_total}/{task.limits.max_rounds}{" "}
                            · Limite {task.limits.max_total_minutes} min
                          </small>
                          <h2>{task.goal}</h2>
                          {task.delivery_id && !delivery && (
                            <button onClick={() => showScope(task.delivery_id!)}>
                              Abrir entrega {task.delivery_id}
                            </button>
                          )}
                          {delivery && task.run_id && (
                            <p>Execução de origem · {task.run_id} · {states[task.run_status ?? ""] || task.run_status}</p>
                          )}
                          {task.wait && <p className="waiting">{task.wait}</p>}
                          {task.depends_on.length > 0 && (
                            <p>Depende de {task.depends_on.join(", ")}</p>
                          )}
                          {selected === 0 && (
                            <>
                              {task.worker && (
                                <p>Worktree · {task.worker.worktree}</p>
                              )}
                              <p>
                                Base · {task.base || "Aguardando atribuição"}
                              </p>
                              <p>
                                {task.reserved
                                  ? "Reserva ativa"
                                  : "Escopo previsto"}{" "}
                                ·{" "}
                                {[...task.paths, ...task.resources].join(" · ")}
                              </p>
                            </>
                          )}
                          {selected === 5 && (
                            <p>
                              Caminhos permitidos · {task.paths.join(", ")} ·{" "}
                              {task.commit
                                ? "Escopo verificado"
                                : "Verificação pendente"}
                            </p>
                          )}
                          {selected === 1 && (
                            <p>
                              {task.worker?.profile || agents.find((a) => a.task_id === task.id)
                                ?.profile || "Sem worker ativo"}{" "}
                              · {task.paths.join(", ")}
                            </p>
                          )}
                          {selected === 2 && (
                            <p>
                              {task.commit
                                ? (task.checks
                                    ? task.checks + " checks aprovados · "
                                    : "Escopo verificado sem comandos de teste · ") +
                                  task.commit
                                : "Sem verificação válida nesta rodada"}
                            </p>
                          )}
                          {selected === 3 && (
                            <p>
                              {task.reviewer
                                ? "Revisão aprovada por " + task.reviewer
                                : task.issues.length
                                  ? "Rever critérios " + task.issues.join(", ")
                                  : "Sem aprovação independente nesta rodada"}
                            </p>
                          )}
                          {selected === 4 && (
                            <p className={task.ready ? "proved" : "waiting"}>
                              {task.ready
                                ? "Revisão comprovada · " + task.commit
                                : "Entrega pendente de checks e revisão válida"}
                            </p>
                          )}
                          {task.ready && (
                            <p>
                              A revisão cobre o contrato completo. A lista
                              associa os critérios ao mesmo commit.
                            </p>
                          )}
                          <ol>
                            {task.criteria.map((c, i) => (
                              <li key={i}>
                                {c}
                                {task.ready && (
                                  <small>
                                    {" "}
                                    · {task.commit?.slice(0, 9)} ·{" "}
                                    {task.reviewer}
                                  </small>
                                )}
                              </li>
                            ))}
                          </ol>
                          <details>
                            <summary>Eventos recentes</summary>
                            {task.history.map((e, i) => (
                              <p key={i}>
                                {new Date(e.at).toLocaleString("pt-BR")} ·{" "}
                                {events[e.kind] ?? e.kind}
                              </p>
                            ))}
                          </details>
                        </div>
                      </>
                    )}
                  </>
                )}
              </>
            ))}
        </div>
        <div className="sidefeed">
          <div>
            <h3>
              <FolderCheck size={17} />
              Prontidão
            </h3>
            {checks ? (
              <>
                <progress
                  value={checks.filter((c) => c.estado === "verificado").length}
                  max={checks.length}
                />
                {checks.map((c) => (
                  <button
                    key={c.item}
                    title={c.evidencia || c.proximo}
                    onClick={() => open("repo")}
                  >
                    {c.estado === "verificado" ? (
                      <CheckCircle2 size={15} />
                    ) : c.estado === "bloqueado" ? (
                      <AlertTriangle className="waiting" size={15} />
                    ) : (
                      <Circle size={15} />
                    )}{" "}
                    {c.item}
                  </button>
                ))}
              </>
            ) : (
              <p>{result?.failed ? "Falha ao ler o projeto" : "Validando…"}</p>
            )}
            <button className="link" onClick={scanAgain}>
              <RefreshCw size={14} /> Revalidar
            </button>
          </div>
          <div>
            <h3>
              <Activity size={17} />
              Equipe da execução · {agents.length}
            </h3>
            {agents.map((a) => (
              <p key={a.id}>
                <b>
                  {a.role} · {a.profile}
                </b>
                <small>
                  {a.model || "modelo padrão"} ·{" "}
                  {a.task_id || states[a.state.state] || a.state.state}
                </small>
              </p>
            ))}
            {!agents.length && <p>Sem agentes ativos</p>}
          </div>
          <div>
            <h3>Consumo da execução</h3>
            {delivery && <small>Somente {id}</small>}
            {connected && current?.usage ? (
              <Consumption usage={current.usage} />
            ) : (
              <p>Sem medição</p>
            )}
          </div>
          <div>
            <h3>Atividade</h3>
            {task?.history.length ? (
              task.history.slice(0, 5).map((e, i) => (
                <p key={i}>
                  {events[e.kind] ?? e.kind}
                  <small>{new Date(e.at).toLocaleTimeString("pt-BR")}</small>
                </p>
              ))
            ) : (
              <p>Aguardando eventos</p>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}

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
