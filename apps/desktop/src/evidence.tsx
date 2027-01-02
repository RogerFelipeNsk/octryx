import { useEffect, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { span, zoneName, type Place, type State, type TaskNode, type Zone } from "./flow";

type Evidence = {
  commit?: string | null;
  subject?: string | null;
  files?:
    | {
        path: string;
        added?: number | null;
        removed?: number | null;
        patch: string;
        hidden_lines: number;
      }[]
    | null;
  hidden_files: number;
  rounds: {
    round: number;
    passed: boolean;
    tests: {
      command: string;
      ok: boolean;
      code?: number | null;
      ms: number;
      timed_out: boolean;
      output: string;
    }[];
    outside: string[];
    sensitive: string[];
    review?: {
      by: string;
      approved: boolean;
      summary: string;
      items: {
        criterion: number;
        severity: "low" | "medium" | "high" | "critical";
        file?: string | null;
        issue: string;
        suggestion?: string | null;
      }[];
    } | null;
  }[];
};
// Dois arquivos com o mesmo nome levam junto a primeira pasta que os separa.
function fileName(path: string, all: string[]) {
  const parts = path.split("/");
  const base = parts.at(-1)!;
  const twins = all.filter((p) => p !== path && p.split("/").at(-1) === base);
  const folder = parts.find((part, i) =>
    twins.some((p) => p.split("/")[i] !== part),
  );
  return folder && folder !== base ? `${base}, ${folder}` : base;
}
type Proof = { title?: string; label: string; meta?: string; state: State; body: ReactNode };

const grave = {
  low: "Observação leve",
  medium: "Observação média",
  high: "Problema grave",
  critical: "Problema crítico",
};
const plural = (n: number, one: string, more: string) =>
  n + " " + (n === 1 ? one : more);
const took = (ms: number) => (ms < 1000 ? ms + " ms" : span(ms));
// "cargo test -p octryxd --test clean_tests -- …" vira "clean_tests".
function brief(command: string) {
  const last = command.split("&&").pop()!.trim();
  const pick = (r: RegExp) => last.match(r)?.[1];
  const named = pick(/ --test[ =](\S+)/);
  const crate = pick(/ (?:-p|--package)[ =](\S+)/);
  const folder = pick(/^cargo test.* --manifest-path[ =](\S+)\/Cargo\.toml/);
  if (named) return named;
  if (crate) return [crate, pick(/ --lib (\w+)/)].filter(Boolean).join(" ");
  return folder ? "Testes de " + folder : last;
}
function Code({ text, diff, more }: { text: string; diff?: boolean; more?: number }) {
  const mark = (line: string) => {
    if (diff)
      return { "+": "add", "-": "cut", "@": "hunk" }[line[0]] ?? undefined;
    return /\bFAILED\b|^error|panicked at|^\s*✕|AssertionError/.test(line)
      ? "bad"
      : undefined;
  };
  return (
    <pre tabIndex={0}>
      {text.split("\n").map((line, i) => (
        <span key={i} className={mark(line)}>
          {line || " "}
        </span>
      ))}
      {!!more && <span className="hunk">mais {more} linhas</span>}
    </pre>
  );
}
export function Criteria({ task }: { task: TaskNode }) {
  return (
    <ol className="criteria">
      {task.criteria.map((c, i) => (
        <li
          key={i}
          data-state={
            task.ready ? "done" : task.issues.includes(i) ? "warn" : "todo"
          }
        >
          <i className="dot" />
          <p>{c}</p>
        </li>
      ))}
    </ol>
  );
}

function proofs(t: TaskNode, zone: Zone, p: Place, ev?: Evidence): Proof[] {
  const last = ev?.rounds.at(-1);
  const where: Proof = {
    label: t.worker ? "Onde foi feito" : "Base",
    state: "todo",
    body: (
      <>
        <h3>{t.worker?.profile ?? "Sem worker agora"}</h3>
        {t.worker && (
          <p>
            Worktree <code>{t.worker.worktree}</code>
          </p>
        )}
        <p>
          Base <code>{t.base ?? "Aguardando atribuição"}</code>
        </p>
      </>
    ),
  };
  if (zone === "queue")
    return [
      {
        label: "Critérios de aceite",
        meta: String(t.criteria.length),
        state: "done",
        body: (
          <>
            <h3>O que precisa ser provado</h3>
            <Criteria task={t} />
          </>
        ),
      },
      {
        label: "Caminhos permitidos",
        meta: String(t.paths.length),
        state: "done",
        body: (
          <>
            <h3>Onde o worker pode escrever</h3>
            <p>Uma alteração fora desta lista é recusada.</p>
            {[...t.paths, ...t.resources].map((x) => (
              <code key={x}>{x}</code>
            ))}
          </>
        ),
      },
      ...(t.depends_on.length || t.wait
        ? [
            {
              label: "Espera",
              state: (t.wait ? "warn" : "done") as State,
              body: (
                <>
                  <h3>{t.wait ?? "Dependências atendidas"}</h3>
                  {t.depends_on.map((x) => (
                    <code key={x}>{x}</code>
                  ))}
                </>
              ),
            },
          ]
        : []),
    ];
  if (zone === "build") {
    const paths = (ev?.files ?? []).map((f) => f.path);
    const files: Proof[] = (ev?.files ?? []).map((f) => ({
      label: fileName(f.path, paths),
      title: f.path,
      meta:
        f.added == null
          ? "binário"
          : [f.added && "+" + f.added, f.removed && "−" + f.removed]
              .filter(Boolean)
              .join(" ") || "vazio",
      state: "done",
      body: (
        <>
          <h3>{f.path}</h3>
          {f.patch ? (
            <Code text={f.patch} diff more={f.hidden_lines} />
          ) : (
            <p>Sem texto para comparar neste arquivo.</p>
          )}
        </>
      ),
    }));
    if (ev?.hidden_files)
      files.push({
        label: `Mais ${ev.hidden_files} arquivos`,
        state: "todo",
        body: <p>Abra o commit no seu editor para ver todos.</p>,
      });
    if (ev && !ev.files)
      files.push({
        label: ev.commit ? "Código não lido" : "Ainda sem envio",
        state: ev.commit ? "warn" : "now",
        body: (
          <p>
            {ev.commit
              ? "O Git não encontrou este commit na pasta do projeto."
              : "Os arquivos aparecem aqui quando o worker enviar a alteração para teste."}
          </p>
        ),
      });
    return [...files, where];
  }
  if (zone === "test") {
    const list: Proof[] = [...(last?.tests ?? [])]
      .sort((a, b) => Number(a.ok) - Number(b.ok))
      .map((x) => ({
        label: brief(x.command),
        title: x.command,
        meta: took(x.ms),
        state: x.ok ? "done" : "warn",
        body: (
          <>
            <h3>
              {x.ok ? "Passou" : x.timed_out ? "Passou do tempo" : "Falhou"} em{" "}
              {took(x.ms)}
            </h3>
            <code>{x.command}</code>
            {x.code != null && <p>Código de saída {x.code}</p>}
            {x.output ? <Code text={x.output} /> : <p>Sem saída.</p>}
          </>
        ),
      }));
    if (last) {
      const wrong = [...last.outside, ...last.sensitive];
      list[wrong.length ? "unshift" : "push"]({
        label: "Escopo",
        meta: wrong.length ? String(wrong.length) : undefined,
        state: wrong.length ? "warn" : "done",
        body: (
          <>
            <h3>
              {last.outside.length
                ? "Arquivos fora do permitido"
                : last.sensitive.length
                  ? "Possível dado sensível"
                  : "Nenhum arquivo fora do permitido"}
            </h3>
            {wrong.map((x) => (
              <code key={x}>{x}</code>
            ))}
          </>
        ),
      });
    }
    if (p.zone === "test" && p.state === "now")
      list.unshift({
        label: "Testes em curso",
        state: "now",
        body: <p>O resultado aparece aqui quando os comandos terminarem.</p>,
      });
    for (const r of ev?.rounds.slice(0, -1).reverse() ?? [])
      if (!r.passed)
        list.push({
          label: "Rodada " + r.round,
          meta: "falhou",
          state: "warn",
          body: r.tests
            .filter((x) => !x.ok)
            .map((x, i) => (
              <div key={i}>
                <h3>{brief(x.command)}</h3>
                <Code text={x.output || "Sem saída."} />
              </div>
            )),
        });
    return list;
  }
  if (zone === "review") {
    const list: Proof[] = [];
    if (p.zone === "review" && p.state === "now")
      list.push({
        label: "Revisão em curso",
        state: "now",
        body: (
          <p>
            O revisor lê a alteração inteira e confere cada critério, sem poder
            escrever.
          </p>
        ),
      });
    const done = [...(ev?.rounds ?? [])].reverse().filter((r) => r.review);
    done.forEach(({ review: r, round }, i) => {
      if (!r) return;
      const old = i > 0 || (p.zone === "review" && p.state === "now");
      list.push({
        label: old ? "Parecer da rodada " + round : "Parecer",
        meta: r.approved ? "aprovou" : "pediu ajuste",
        state: r.approved ? "done" : "warn",
        body: (
          <>
            <h3>
              {r.by} {r.approved ? "aprovou" : "pediu ajuste"}
            </h3>
            <p>{r.summary}</p>
          </>
        ),
      });
      for (const x of r.items)
        list.push({
          label: grave[x.severity],
          meta: "critério " + (x.criterion + 1),
          state: ["low", "medium"].includes(x.severity) ? "todo" : "warn",
          body: (
            <>
              <h3>{grave[x.severity]}</h3>
              {x.file && <code>{x.file}</code>}
              <p>{x.issue}</p>
              {x.suggestion && (
                <>
                  <h3>Sugestão</h3>
                  <p>{x.suggestion}</p>
                </>
              )}
              {t.criteria[x.criterion] && (
                <>
                  <h3>Critério relacionado</h3>
                  <p>{t.criteria[x.criterion]}</p>
                </>
              )}
            </>
          ),
        });
    });
    return list;
  }
  if (zone === "ready")
    return [
      {
        label: "Commit aprovado",
        meta: t.commit?.slice(0, 8),
        state: "done",
        body: (
          <>
            <h3>{ev?.subject ?? "Commit aprovado"}</h3>
            <code>{t.commit}</code>
            <p>
              Testes e revisão valem para este commit. Se ele mudar, a prova
              deixa de valer.
            </p>
            <Criteria task={t} />
          </>
        ),
      },
    ];
  return [
    {
      label: "Integrada",
      meta: t.commit?.slice(0, 8),
      state: "done",
      body: (
        <>
          <h3>O commit já está na branch aberta no projeto</h3>
          <code>{t.commit}</code>
          <p>O Octryx ainda não acompanha o PR nem o CI.</p>
        </>
      ),
    },
  ];
}

/** O que há dentro de uma ventosa: a lista de provas e a prova escolhida. */
export function Proofs({
  task,
  run,
  zone,
  place,
  item,
  choose,
}: {
  task: TaskNode;
  run: string;
  zone: Zone;
  place: Place;
  item: number;
  choose: (item: number) => void;
}) {
  // Uma nova rodada ou um novo estado pede nova leitura.
  const key = [
    task.run_id ?? run,
    task.id,
    task.status,
    task.round,
    task.rounds_total,
    task.commit,
  ].join("|");
  const [result, set] = useState<{ key: string; ev?: Evidence }>();
  const [attempt, retry] = useState(0);
  const needed = zone !== "queue" && zone !== "merged";
  useEffect(() => {
    if (!needed) return;
    let active = true;
    invoke<Evidence>("evidence", { run: task.run_id ?? run, task: task.id })
      .then((ev) => {
        if (!Array.isArray(ev?.rounds)) throw Error();
        if (active) set({ key, ev });
      })
      .catch(() => {
        if (active) set({ key });
      });
    return () => {
      active = false;
    };
  }, [key, attempt, needed]);
  const loaded = result?.key === key ? result : undefined;
  if (needed && !loaded)
    return <p className="card padded">Lendo as provas…</p>;
  const list = proofs(task, zone, place, loaded?.ev);
  const index = Math.min(item, list.length - 1);
  const failed = needed && !loaded?.ev;
  return (
    <>
      {failed && (
        <div className="card padded notice" role="alert">
          <p>
            Não foi possível ler as provas desta tarefa. Confira se o daemon
            está aberto e tente de novo.
          </p>
          <button className="link" onClick={() => retry(attempt + 1)}>
            Tentar de novo
          </button>
        </div>
      )}
      {list.length > 0 ? (
        <div className="card dive">
          <ol aria-label={"Provas de " + zoneName[zone]}>
            {list.map((x, i) => (
              <li key={i}>
                <button
                  aria-pressed={i === index}
                  data-state={x.state}
                  title={x.title ?? x.label}
                  onClick={() => choose(i)}
                >
                  <i className="dot" />
                  <b>{x.label}</b>
                  <small>{x.meta}</small>
                </button>
              </li>
            ))}
          </ol>
          <div className="proof" key={index}>
            {list[index].body}
          </div>
        </div>
      ) : (
        !failed && (
          <p className="card padded">Nenhuma prova registrada nesta etapa.</p>
        )
      )}
    </>
  );
}
