export type Agent = {
  id: string;
  profile: string;
  role: string;
  state: { state: string };
  model?: string;
  task_id?: string;
  activity?: {
    last_signal?: string;
    signal_age_ms?: number;
    pty_age_ms?: number;
  };
};
export type Task = {
  id: string;
  status: string;
  orphan: boolean;
  owner?: string;
  round: number;
};
export type Row = {
  id: string;
  path: string;
  status: "ACTIVE" | "PAUSED" | "ENDED" | "ENDING" | "RESUMING" | "PAUSING";
  agents: Agent[];
  tasks: Task[];
  paused_at?: string;
  profile?: string;
  checkpoint_tasks: string[];
  unconfined: boolean;
};
export type Approval = {
  approval_id: string;
  session_id: string;
  role: string;
  tool: string;
  workdir: string;
  command: string;
  command_truncated: boolean;
  rule?: string;
  targets?: string[];
  task_id?: string;
  expires_at: string;
  waiting_decision: boolean;
};
export type Board = { runs: Row[]; approvals: Approval[] };
export function project(path: string) {
  return path.split("/").filter(Boolean).pop() || path || "Sem projeto";
}
export type Alert = {
  key: string;
  title: string;
  subtitle: string;
  path: string;
  approval?: Approval;
  agent?: Agent;
  task?: Task;
};
export function alerts({ runs, approvals }: Board) {
  const pending: Alert[] = approvals.map((a) => {
    const owner = runs.find((r) => r.agents.some((s) => s.id === a.session_id));
    return {
      key: "approval/" + a.approval_id,
      title: "Aprovação · " + a.tool,
      subtitle: a.task_id || a.session_id,
      path: owner?.path || a.workdir || "",
      approval: a,
    };
  });
  for (const r of runs) {
    for (const a of r.agents)
      if (
        a.state.state === "needs_attention" &&
        !approvals.some((p) => p.session_id === a.id)
      )
        pending.push({
          key: r.id + "/agent/" + a.id,
          title: "Agente precisa de atenção",
          subtitle: a.id,
          path: r.path,
          agent: a,
        });
    for (const t of r.tasks)
      if (t.orphan || ["BLOCKED", "ESCALATED"].includes(t.status))
        pending.push({
          key: r.id + "/task/" + t.id,
          title: t.orphan
            ? "Tarefa sem agente"
            : t.status === "BLOCKED"
              ? "Tarefa bloqueada"
              : "Tarefa escalada",
          subtitle: t.id,
          path: r.path,
          task: t,
        });
  }
  return pending;
}
export const states: Record<string, string> = {
  busy: "Ocupado",
  idle: "Disponível",
  needs_attention: "Precisa de atenção",
  starting: "Iniciando",
  BLOCKED: "Bloqueada",
  IN_PROGRESS: "Em andamento",
  ESCALATED: "Escalada",
  ASSIGNED: "Atribuída",
  REVIEWING: "Em revisão",
  CREATED: "Criada",
  APPROVED: "Aprovada",
  CANCELLED: "Cancelada",
  SUBMITTED: "Enviada",
  CHECKING: "Verificando",
  CHANGES_REQUESTED: "Correção solicitada",
};
export function AgentInfo({
  agent: a,
  tasks = [],
}: {
  agent: Agent;
  tasks?: Task[];
}) {
  const signal = a.activity;
  const age = signal?.signal_age_ms ?? signal?.pty_age_ms;
  const ids = tasks.filter((t) => t.owner === a.id).map((t) => t.id);
  return (
    <article>
      <b>
        {a.role} · {a.profile}
      </b>
      　{states[a.state.state] || a.state.state}
      <code>{a.id}</code>
      Modelo configurado · {a.model || "Não informado"}
      <br />
      Tarefa · {ids.join(", ") || a.task_id || "Sem atribuição informada"}
      <br />
      Último sinal ·{" "}
      {signal?.last_signal || (age != null ? "Terminal" : "Não informado")}{" "}
      {age != null && "há " + Math.floor(age / 1000) + " s na leitura"}
    </article>
  );
}
export function TaskInfo({ task: t }: { task: Task }) {
  return (
    <article>
      <b>{t.id}</b> · {states[t.status] || t.status} · Rodada {t.round}
      <code>
        {t.orphan ? "Sem agente ativo" : t.owner || "Responsável não informado"}
      </code>
    </article>
  );
}
export function RequestInfo({ request: a }: { request: Approval }) {
  return (
    <article>
      <b>
        {a.tool} · {a.role}
      </b>
      <code>{a.approval_id}</code>
      Sessão <code>{a.session_id}</code>Tarefa{" "}
      <code>{a.task_id || "Sem tarefa"}</code>
      Pasta de trabalho <code>{a.workdir || "Não informada"}</code>Regra{" "}
      <code>{a.rule || "Não informada"}</code>
      Alvos <code>{a.targets?.join("\n") || "Não informados"}</code>
      Prazo do hook · {new Date(a.expires_at).toLocaleString("pt-BR")}
      <pre dir="ltr">{a.command || "Comando ausente"}</pre>
      {(a.command_truncated || !a.command.trim()) && (
        <strong>Comando incompleto. Apenas a negativa é permitida.</strong>
      )}
    </article>
  );
}
