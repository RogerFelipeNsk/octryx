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
import "./delivery.css";

type Node = {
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
type Plan = { run: string; status: string; nodes: Node[] };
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
  runs,
  query,
  snapshot,
  connected,
}: {
  runs: Row[];
  query: string;
  snapshot?: Board;
  connected: boolean;
}) {
  const [rid, pick] = useState("");
  const run = runs.find((r) => r.id === rid) ?? runs[0];
  const id = run?.id;
  const [plan, setPlan] = useState<Plan>();
  const [error, fail] = useState("");
  const [attempt, retry] = useState(0);
  const [tid, select] = useState("");
  const [step, focus] = useState<number>();
  useEffect(() => {
    if (!id || !connected) return;
    let active = true;
    invoke<Plan>("delivery", { run: id })
      .then((p) => {
        if (!p || p.run !== id || !Array.isArray(p.nodes))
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
  }, [id, snapshot, connected, attempt]);
  if (!run)
    return <p>Abra uma execução e delegue uma tarefa pela aba Tarefas.</p>;
  const current = plan?.run === id ? plan : undefined;
  const nodes = current?.nodes ?? [];
  const matches = nodes.filter((n) =>
    [n.id, n.goal, ...n.resources, ...n.paths]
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
  const agents = run.agents.filter((a) => a.state.state !== "exited");
  return (
    <div className="pipeline">
      <div className="picker">
        <select
          aria-label="Execução da esteira"
          value={id}
          onChange={(e) => {
            pick(e.target.value);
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
        <button aria-label="Atualizar plano" onClick={() => retry(attempt + 1)}>
          <RefreshCw size={16} />
        </button>
      </div>
      {!connected ? (
        <p>Reconecte o daemon para consultar as evidências.</p>
      ) : error ? (
        <p role="alert">{error}</p>
      ) : !current ? (
        <p>Carregando plano…</p>
      ) : (
        <>
          <div className="summary">
            <b>
              {done}/{nodes.length} com provas
            </b>{" "}
            · {agents.length} agentes ·{" "}
            {current.status === "PAUSED"
              ? "Execução pausada"
              : current.status === "ENDED"
                ? "Histórico"
                : nodes.filter((t) => t.reserved).length +
                  " em execução ou reservadas"}
          </div>
          {agents.map((a) => (
            <div className="person" key={a.id}>
              {a.role} · {a.profile} · {a.model || "modelo padrão"} ·{" "}
              {a.task_id || states[a.state.state] || a.state.state}
            </div>
          ))}
          {!task ? (
            <p>
              {nodes.length
                ? "Nenhuma tarefa corresponde à busca."
                : "Crie o primeiro contrato em Tarefas e confirme a delegação."}
            </p>
          ) : (
            <>
              <h2>Plano de execução</h2>
              <Graph nodes={matches} selected={task} choose={choose} />
              <div className="rail">
                {stages.map((label, i) => {
                  const Icon = icons[i];
                  return (
                    <button
                      key={label}
                      data-passed={i < stage || task.ready}
                      aria-pressed={selected === i}
                      onClick={() => focus(i)}
                    >
                      <Icon size={21} />
                      {label}
                    </button>
                  );
                })}
              </div>
              <div className="details">
                <small>
                  {task.id} · {states[task.status] || task.status} · Rodada{" "}
                  {task.rounds_total}/{task.limits.max_rounds} · Limite{" "}
                  {task.limits.max_total_minutes} min
                </small>
                <h2>{task.goal}</h2>
                {task.wait && <p className="waiting">{task.wait}</p>}
                {task.depends_on.length > 0 && (
                  <p>Depende de {task.depends_on.join(", ")}</p>
                )}
                {selected === 0 && (
                  <>
                    {task.worker && <p>Worktree · {task.worker.worktree}</p>}
                    <p>Base · {task.base || "Aguardando atribuição"}</p>
                    <p>
                      {task.reserved ? "Reserva ativa" : "Escopo previsto"} ·{" "}
                      {[...task.paths, ...task.resources].join(" · ")}
                    </p>
                  </>
                )}
                {selected === 1 && (
                  <p>
                    {agents.find((a) => a.task_id === task.id)?.profile ||
                      "Sem worker ativo"}{" "}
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
                    A revisão cobre o contrato completo. A lista associa os
                    critérios ao mesmo commit.
                  </p>
                )}
                <ol>
                  {task.criteria.map((c, i) => (
                    <li key={i}>
                      {c}
                      {task.ready && (
                        <small>
                          {" "}
                          · {task.commit?.slice(0, 9)} · {task.reviewer}
                        </small>
                      )}
                    </li>
                  ))}
                </ol>
                <details>
                  <summary>Eventos recentes</summary>
                  {task.history.map((e, i) => (
                    <p key={i}>
                      {new Date(e.at).toLocaleString("pt-BR")} · {e.kind}
                    </p>
                  ))}
                </details>
              </div>
            </>
          )}
        </>
      )}
    </div>
  );
}
