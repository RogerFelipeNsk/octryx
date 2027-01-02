import { AlertTriangle, CheckCircle2, Circle, CircleDot } from "lucide-react";

export type TaskNode = {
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
  // Ausente quando o Git local não respondeu.
  integrated?: boolean | null;
  criteria: string[];
  base?: string;
  commit?: string;
  reviewer?: string;
  checks: number;
  issues: number[];
  history: { kind: string; at: string; round?: number }[];
};
export type State = "done" | "now" | "todo" | "warn";
export const marks = {
  done: CheckCircle2,
  now: CircleDot,
  todo: Circle,
  warn: AlertTriangle,
};

export const zones = [
  ["queue", "Fila"],
  ["build", "Construção"],
  ["test", "Testes"],
  ["review", "Revisão"],
  ["ready", "Pronta"],
  ["merged", "Integrada"],
] as const;
export type Zone = (typeof zones)[number][0];
export const zoneName = Object.fromEntries(zones) as Record<Zone, string>;
const order = (z: Zone) => zones.findIndex(([key]) => key === z);

// A etapa em que a tarefa entra quando cada evento acontece.
const enters: Record<string, Zone> = {
  created: "queue",
  assigned: "build",
  started: "build",
  resumed: "build",
  returned: "build",
  reassigned: "build",
  submitted: "test",
  checking: "test",
  "checks.passed": "review",
  "checks.failed": "build",
  changes_requested: "build",
  approved: "ready",
};
// A etapa onde está a prova de cada evento.
export const proofOf: Record<string, Zone> = {
  ...enters,
  submitted: "build",
  "checks.passed": "test",
  "checks.failed": "test",
  changes_requested: "review",
  approved: "review",
};

export type Place = {
  zone: Zone;
  // Cor do braço e da ventosa em que a tarefa está. Em correção elas diferem.
  state: State;
  stage: State;
  text: string;
  // " há 6 min", separado para o cartão poder mostrar só o texto.
  since: string;
  // Etapa que recusou a última rodada.
  back?: Zone;
  halted?: boolean;
  cancelled?: boolean;
};
export function place(t: TaskNode, running: boolean, now: number): Place {
  const live = t.run_status ? t.run_status === "ACTIVE" : running;
  const ago = (at = t.history[0]?.at) =>
    at ? " há " + span(Math.max(0, now - Date.parse(at))) : "";
  const spot = (zone: Zone, state: State, text: string, since = ""): Place => ({
    zone,
    state,
    stage: state,
    text,
    since,
  });
  if (t.ready)
    return t.integrated
      ? spot("merged", "done", "Integrada na base")
      : spot("ready", "done", `Aprovada por ${t.reviewer}`, ago());
  const last = t.history.find((e) => enters[e.kind]);
  const reached = last ? enters[last.kind] : "queue";
  if (["BLOCKED", "ESCALATED"].includes(t.status))
    return {
      ...spot(
        reached,
        "warn",
        t.status === "BLOCKED" ? "Bloqueada" : "Escalada para você",
        ago(),
      ),
      halted: true,
    };
  if (t.status === "CANCELLED") {
    // Para na etapa mais avançada, para as provas continuarem ao alcance.
    const far = Math.max(0, ...t.history.map((e) => order(enters[e.kind] ?? "queue")));
    return { ...spot(zones[far][0], "todo", "Cancelada", ago()), cancelled: true };
  }
  if (t.status === "APPROVED")
    return spot("review", "warn", "Aprovada sem prova válida");
  if (t.status === "CREATED")
    return t.wait
      ? spot("queue", "todo", t.wait)
      : spot("queue", "todo", "Na fila", ago());
  const zone: Zone =
    t.status === "REVIEWING"
      ? "review"
      : ["SUBMITTED", "CHECKING"].includes(t.status)
        ? "test"
        : "build";
  const verdict = t.history.find((e) =>
    ["checks.failed", "changes_requested", "checks.passed"].includes(e.kind),
  );
  if (zone === "build" && verdict && verdict.kind !== "checks.passed") {
    const back = proofOf[verdict.kind];
    const why = back === "test" ? "Testes falharam" : "Revisão pediu ajuste";
    return {
      zone,
      back,
      state: "warn",
      stage: live ? "now" : "todo",
      text: why + (live ? ", corrigindo" : ", parada"),
      since: live ? ago(verdict.at) : "",
    };
  }
  if (!live) return spot(zone, "todo", "Parada em " + zoneName[zone].toLowerCase());
  const round = t.rounds_total > 1 ? `, rodada ${t.rounds_total}` : "";
  const doing = {
    build: (t.worker?.profile ?? "Worker") + " construindo",
    test: "Testando",
    review: "Em revisão",
  }[zone as "build" | "test" | "review"];
  return spot(zone, "now", doing, ago() + round);
}

// As ventosas: uma por etapa, da fila até a integração.
export type Stage = {
  zone: Zone;
  name: string;
  state: State;
  text: string;
  time: string;
  open: boolean;
};
const count = (n: number, one: string, more: string) =>
  n + " " + (n === 1 ? one : more);
export function stages(t: TaskNode, p: Place, now: number): Stage[] {
  const at = order(p.zone);
  const reach = Math.max(at, p.back ? order(p.back) : 0);
  const spent: Partial<Record<Zone, number>> = {};
  for (const s of segments(t, p.state === "now" || p.back ? now : undefined)) {
    const zone = phaseZone[s.phase];
    spent[zone] = (spent[zone] ?? 0) + s.to - s.from;
  }
  return zones.map(([zone, name], i) => {
    const state: State =
      p.back === zone ? "warn" : i === at ? p.stage : i < at ? "done" : "todo";
    const words: Record<Zone, string> = {
      queue: count(t.criteria.length, "critério", "critérios"),
      build:
        state === "done" ? "Concluída" : (t.worker?.profile ?? "Em curso"),
      test:
        state === "warn"
          ? "Falhou"
          : state === "done" && t.checks
            ? count(t.checks, "comando", "comandos")
            : state === "done"
              ? "Passou"
              : "Em curso",
      review:
        state === "warn"
          ? "Pediu ajuste"
          : state === "done"
            ? (t.reviewer ?? "Concluída")
            : "Em curso",
      ready: t.commit?.slice(0, 8) ?? "",
      merged: t.commit?.slice(0, 8) ?? "",
    };
    const open = i <= reach;
    const unknown = zone === "merged" && t.ready && t.integrated == null;
    return {
      zone,
      name,
      state,
      open,
      text: open
        ? state === "todo" && zone !== "queue"
          ? p.cancelled
            ? "Cancelada"
            : "Parada"
          : words[zone]
        : unknown ? "Não verificada" : "Pendente",
      time: open && spent[zone] ? span(spent[zone]) : "",
    };
  });
}

type Phase = "wait" | "build" | "check" | "review" | "fix" | "stuck";
type Segment = { phase: Phase; from: number; to: number };
const phaseNames: Record<Phase, string> = {
  wait: "Na fila",
  build: "Construção",
  check: "Testes",
  review: "Revisão",
  fix: "Correção",
  stuck: "Parada",
};
const phaseZone: Record<Phase, Zone> = {
  wait: "queue",
  build: "build",
  check: "test",
  review: "review",
  fix: "build",
  stuck: "build",
};
export function segments(t: TaskNode, now?: number): Segment[] {
  const list: Segment[] = [];
  let phase: Phase | null = null;
  let from = 0;
  let last = 0;
  for (const e of [...t.history].reverse()) {
    const at = Date.parse(e.at);
    if (Number.isNaN(at)) continue;
    let next: Phase | null | undefined;
    if (e.kind === "created") next = "wait";
    else if (["assigned", "started", "resumed", "returned"].includes(e.kind))
      next = phase === "fix" || (e.round ?? 0) > 1 ? "fix" : "build";
    else if (["submitted", "checking"].includes(e.kind)) next = "check";
    else if (e.kind === "checks.passed") next = "review";
    else if (["checks.failed", "changes_requested"].includes(e.kind))
      next = "fix";
    else if (["blocked", "escalated"].includes(e.kind)) next = "stuck";
    else if (["approved", "cancelled"].includes(e.kind)) next = null;
    last = at;
    if (next === undefined || next === phase) continue;
    if (phase) list.push({ phase, from, to: at });
    phase = next;
    from = at;
  }
  if (phase) list.push({ phase, from, to: Math.max(now ?? last, from) });
  return list;
}
export function span(ms: number) {
  const s = Math.round(ms / 1000);
  if (s < 60) return s + " s";
  const min = Math.round(s / 60);
  if (min < 60) return min + " min";
  const h = Math.floor(min / 60);
  if (h < 48) return h + " h" + (min % 60 ? " " + (min % 60) + " min" : "");
  return Math.round(h / 24) + " dias";
}
const clock = (at: number) =>
  new Date(at).toLocaleTimeString("pt-BR", {
    hour: "2-digit",
    minute: "2-digit",
  });

// O tempo de trabalho fica em escala. Intervalos longos sem nenhum trabalho são
// encurtados e marcados, senão uma pausa de horas esconderia as tarefas.
function axis(rows: Segment[][]) {
  const all = rows.flat();
  const work = all
    .filter((s) => s.phase !== "wait")
    .sort((a, b) => a.from - b.from);
  const lo = Math.min(...all.map((s) => s.from));
  const hi = Math.max(...all.map((s) => s.to));
  const busy: [number, number][] = [];
  for (const s of work) {
    const prev = busy.at(-1);
    if (prev && s.from <= prev[1]) prev[1] = Math.max(prev[1], s.to);
    else busy.push([s.from, s.to]);
  }
  const total = busy.reduce((n, [a, b]) => n + b - a, 0);
  const cap = total ? Math.max(total * 0.07, 1000) : Infinity;
  const pieces: { from: number; to: number; size: number; idle: boolean }[] =
    [];
  let at = lo;
  for (const [a, b] of [...busy, [hi, hi]]) {
    if (a > at)
      pieces.push({ from: at, to: a, size: Math.min(a - at, cap), idle: true });
    if (b > a) pieces.push({ from: a, to: b, size: b - a, idle: false });
    at = Math.max(at, b);
  }
  const size = pieces.reduce((n, p) => n + p.size, 0) || 1;
  const place = (t: number) => {
    let sum = 0;
    for (const p of pieces) {
      if (t <= p.to)
        return (
          ((sum + (Math.max(0, t - p.from) / (p.to - p.from)) * p.size) /
            size) *
          100
        );
      sum += p.size;
    }
    return 100;
  };
  const ticks: number[] = [];
  const edges = [hi, ...pieces.filter((p) => !p.idle).map((p) => p.from), lo];
  for (const t of edges)
    if (ticks.every((k) => Math.abs(place(k) - place(t)) > 11)) ticks.push(t);
  const cuts = pieces.filter((p) => p.idle && p.to - p.from > p.size * 1.5);
  return { place, ticks, cuts };
}

export function Timeline({
  tasks,
  selected,
  now,
  choose,
}: {
  tasks: TaskNode[];
  selected?: TaskNode;
  now?: number;
  choose: (t: TaskNode) => void;
}) {
  const rows = tasks.map((t) =>
    segments(
      t,
      // Só tarefas em andamento avançam com o relógio.
      ["APPROVED", "CANCELLED"].includes(t.status) ? undefined : now,
    ),
  );
  if (!rows.flat().length)
    return <p className="quiet">As tarefas aparecem aqui quando começarem.</p>;
  const { place, ticks, cuts } = axis(rows);
  const used = new Set(rows.flat().map((s) => s.phase));
  return (
    <div className="timeline">
      {tasks.map((t, i) => {
        const work = rows[i].filter((s) => s.phase !== "wait");
        const time = work.length ? work.at(-1)!.to - work[0].from : 0;
        return (
          <button
            key={t.id}
            aria-pressed={selected === t}
            onClick={() => choose(t)}
            title={t.goal}
          >
            <b>{t.id}</b>
            <div className="track">
              {cuts.map((c) => (
                <i
                  key={c.from}
                  className="cut"
                  style={{
                    left: place(c.from) + "%",
                    width: place(c.to) - place(c.from) + "%",
                  }}
                />
              ))}
              {rows[i].map((s) => (
                <i
                  key={s.phase + s.from}
                  data-phase={s.phase}
                  title={`${phaseNames[s.phase]}, ${clock(s.from)} a ${clock(s.to)}, ${span(s.to - s.from)}`}
                  style={{
                    left: place(s.from) + "%",
                    width: place(s.to) - place(s.from) + "%",
                  }}
                />
              ))}
            </div>
            <small>{work.length ? span(time) : "Na fila"}</small>
          </button>
        );
      })}
      <div className="scale" aria-hidden>
        {ticks.map((t) => (
          <small
            key={t}
            data-edge={place(t) > 94 ? "end" : place(t) < 4 ? "start" : ""}
            style={{ left: place(t) + "%" }}
          >
            {clock(t)}
          </small>
        ))}
      </div>
      <div className="key">
        {(Object.keys(phaseNames) as Phase[])
          .filter((p) => used.has(p))
          .map((p) => (
            <small key={p}>
              <i data-phase={p} />
              {phaseNames[p]}
            </small>
          ))}
        {cuts.length > 0 && (
          <small>
            <i className="cut" />
            Tempo parado, encurtado
          </small>
        )}
      </div>
    </div>
  );
}
