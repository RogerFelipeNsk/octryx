import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AlertTriangle } from "lucide-react";
import { expired } from "./actions";
import { states, type Agent, type Approval } from "./board";
import { span } from "./flow";

type Step = { at: string; tool: string; text: string; action: string };
const roles: Record<string, string> = {
  lead: "Orquestrador",
  worker: "Worker",
  reviewer: "Revisor",
};
export const roleName = (role: string) => roles[role.toLowerCase()] ?? role;
// Cada agente dá um nome às ferramentas. Interessa o que ele está fazendo.
function kind(tool: string) {
  if (/mcp/i.test(tool)) return "Octryx";
  if (/edit|write|patch/i.test(tool)) return "Escrita";
  if (/command|bash|shell|exec/i.test(tool)) return "Comando";
  if (/read|view|grep|glob|search|list/i.test(tool)) return "Leitura";
  return tool;
}
const outcome: Record<string, string> = {
  ask: "pediu sua decisão",
  deny: "negado pela política",
};
// A pasta do worker se repete em todo caminho e esconde o nome do arquivo.
const short = (text: string, root?: string) =>
  root ? text.split(root + "/").join("") : text;

// Um agente parado à espera da pessoa: um pedido ao Octryx ou uma pergunta no terminal.
export type Stop = { agent: Agent; task?: string; request?: Approval };
export function stopsOf(agents: Agent[], approvals: Approval[]): Stop[] {
  return agents.flatMap((agent): Stop[] => {
    const own = approvals.filter((a) => a.session_id === agent.id);
    if (own.length)
      return own.map((request) => ({
        agent,
        task: request.task_id ?? agent.task_id,
        request,
      }));
    return agent.state.state === "needs_attention"
      ? [{ agent, task: agent.task_id }]
      : [];
  });
}

// O comando fica à vista. Decidir abre a mesma revisão da Fila.
export function Halt({
  stop,
  decide,
}: {
  stop: Stop;
  decide: (a: Approval) => void;
}) {
  const { agent, request: a } = stop;
  if (!a) return <Question agent={agent} />;
  const targets = a.targets?.length ?? 0;
  return (
    <section className="card padded ask" aria-label="Pedido de decisão">
      <h3>
        <AlertTriangle size={16} />
        {agent.profile} parou e espera sua decisão
      </h3>
      <pre dir="ltr">{short(a.command, a.workdir) || "Comando ausente"}</pre>
      <div>
        <small>
          {a.rule && `Regra ${a.rule}. `}
          {targets > 0 &&
            (targets > 1
              ? targets + " arquivos atingidos. "
              : "1 arquivo atingido. ")}
          {expired(a) &&
            "O prazo do agente passou, mas o pedido continua aberto."}
        </small>
        <button className="primary" onClick={() => decide(a)}>
          Revisar e decidir
        </button>
      </div>
    </section>
  );
}

// O Octryx não responde por dentro do agente: só leva a pessoa até o terminal dele.
function Question({ agent }: { agent: Agent }) {
  const [command, set] = useState("");
  const [copied, mark] = useState(false);
  const text = useRef<HTMLPreElement>(null);
  useEffect(() => {
    let active = true;
    invoke<string>("attach_command", { session: agent.id })
      .then((c) => active && set(c))
      .catch(() => active && set("octryx attach " + agent.id));
    return () => {
      active = false;
    };
  }, [agent.id]);
  function copy() {
    getSelection()?.selectAllChildren(text.current!);
    mark(document.execCommand("copy"));
  }
  return (
    <section className="card padded ask" aria-label="Pergunta no terminal">
      <h3>
        <AlertTriangle size={16} />
        {agent.profile} fez uma pergunta no terminal dele e espera você
      </h3>
      <pre dir="ltr" ref={text}>
        {command}
      </pre>
      <div>
        <small>
          Em geral é uma permissão para a última ação dele. Cole o comando em um
          terminal, responda e saia com Ctrl-] e depois d.
        </small>
        <button className="primary" disabled={!command} onClick={copy}>
          {copied ? "Copiado" : "Copiar comando"}
        </button>
      </div>
    </section>
  );
}

// Quem espera a pessoa aparece ocioso para o Octryx, mas não está disponível.
export const moodOf = (a: Agent, stops: Stop[]) =>
  stops.some((s) => s.agent.id === a.id)
    ? { state: "needs_attention", text: "esperando você" }
    : {
        state: a.state.state,
        text: (states[a.state.state] || a.state.state).toLowerCase(),
      };

type Shared = {
  run: string;
  stops: Stop[];
  root?: string;
  now: number;
  read: number;
};
export function Live({ agents, ...rest }: Shared & { agents: Agent[] }) {
  return (
    <div className="card padded">
      <h3>Agora neste braço</h3>
      {agents.map((a) => (
        <Session key={a.id} agent={a} {...rest} />
      ))}
    </div>
  );
}

function Session({
  run,
  stops,
  agent: a,
  root,
  now,
  read,
}: Shared & { agent: Agent }) {
  const [steps, show] = useState<Step[]>();
  const [failed, fail] = useState(false);
  useEffect(() => {
    let active = true;
    invoke<Step[]>("activity", { run, session: a.id })
      .then((list) => {
        if (!Array.isArray(list)) throw Error("Atividade inválida");
        if (!active) return;
        show(list);
        fail(false);
      })
      .catch(() => active && fail(true));
    return () => {
      active = false;
    };
  }, [run, a.id, now]);
  const quiet = a.activity?.signal_age_ms ?? a.activity?.pty_age_ms;
  const mood = moodOf(a, stops);
  return (
    <>
      <p className="member" data-busy={mood.state}>
        <b>{a.profile}</b>
        <small>
          {roleName(a.role)}, {mood.text}
          {a.model && `, modelo ${a.model}`}
          {quiet != null &&
            `, último sinal há ${span(quiet + Math.max(0, now - read))}`}
        </small>
      </p>
      {failed ? (
        <p className="quiet">Não foi possível ler a atividade deste agente.</p>
      ) : steps && !steps.length ? (
        <p className="quiet">Nenhuma ação registrada ainda.</p>
      ) : (
        <ol className="steps">
          {steps?.map((s, i) => (
            <li key={s.at + i} data-action={s.action}>
              <b>{kind(s.tool)}</b>
              <code dir="ltr" title={s.text}>
                {short(s.text, root)}
              </code>
              {outcome[s.action] && <small>{outcome[s.action]}</small>}
              <time>
                {new Date(s.at).toLocaleTimeString("pt-BR", {
                  hour: "2-digit",
                  minute: "2-digit",
                })}
              </time>
            </li>
          ))}
        </ol>
      )}
    </>
  );
}
