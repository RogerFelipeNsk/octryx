import { useState, useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";

const labels = {
  title: "Título",
  objective: "Objetivo",
  acceptance: "Critérios de aceite",
  scope: "Escopo",
  validation: "Como validar",
  owner: "Responsável",
};
const mapLabels = {
  board: "Board",
  group: "Grupo",
  description: "Descrição",
  acceptance: "Aceite",
  owner: "Responsável",
  status: "Status",
};
const empty = {
  title: "",
  objective: "",
  acceptance: "",
  scope: "",
  validation: "",
  owner: "",
};
const initial = {
  board: "",
  group: "",
  description: "",
  acceptance: "",
  owner: "",
  status: "",
};
type Fields = typeof empty;
type Draft = {
  id: string;
  origin?: string;
  fields: Fields;
  stage: string;
  questions: string[];
};
type Card = { id: string; fields: Fields; status: string; revision: string };
type Preview = { id: string; from: string; to: string; confirmation: string };
export type Check = {
  item: string;
  estado: string;
  evidencia: string;
  proximo: string;
};
type View = {
  encrypted?: boolean;
  retention_days?: number;
  readiness?: Check[];
  aviso?: string;
  version: number;
  connection?: {
    name: string;
    account: string;
    user: string;
    map: typeof initial;
    write: boolean;
    can_publish: boolean;
    missing: string[];
  };
  cards: Card[];
  drafts: Draft[];
  stale: boolean;
  last_sync?: number;
  calls: number;
  bytes: number;
  selected?: string;
  preview?: Preview;
  pending?: Preview;
  more: boolean;
  last_receipt?: Preview;
  retry_at: number;
};
type Embedded = {
  checks?: Check[];
  refresh?: () => void;
  sent?: (id: string, run: string, delivery: string) => void;
};
export function Intake({
  checks,
  refresh,
  sent,
  folder,
  query,
  providers,
  runs,
}: {
  folder: string;
  query: string;
  providers: string[];
  runs: string[];
} & Embedded) {
  const [provider, setProvider] = useState(providers[0] || "local");
  const [name, setName] = useState("");
  if (!folder)
    return (
      <section>
        Selecione o projeto acima. Para cadastrar uma pasta sem execução, rode{" "}
        <code>octryx board listar</code> na raiz do projeto.
      </section>
    );
  return (
    <div className="intake">
      <div className="buttons">
        <label>
          Fonte{" "}
          <select
            value={provider}
            onChange={(e) => setProvider(e.target.value)}
          >
            {[...new Set(["local", "monday", ...providers, provider])].map(
              (p) => (
                <option key={p} value={p}>
                  {p === "local" ? "Local" : p}
                </option>
              ),
            )}
          </select>
        </label>
        <details>
          <summary>Outro conector</summary>
          <label>
            Identificador do conector instalado
            <input value={name} onChange={(e) => setName(e.target.value)} />
          </label>
          <button
            disabled={!/^[a-z0-9_-]{1,40}$/.test(name)}
            onClick={() => setProvider(name)}
          >
            Selecionar fonte
          </button>
        </details>
      </div>
      <Workspace
        checks={checks}
        refresh={refresh}
        sent={sent}
        key={provider}
        runs={runs}
        provider={provider}
        folder={folder}
        query={query}
      />
    </div>
  );
}
function Workspace({
  checks,
  refresh,
  sent,
  runs,
  provider,
  folder,
  query,
}: {
  provider: string;
  runs: string[];
  folder: string;
  query: string;
} & Embedded) {
  const [view, setView] = useState<View>();
  const [retention, keep] = useState("");
  const [mapping, map] = useState(initial);
  const [fields, edit] = useState(empty);
  const [selected, pick] = useState("");
  const [busy, lock] = useState(false);
  const [error, report] = useState("");
  const [status, change] = useState("");
  const [preview, show] = useState<Preview>();
  const [dirty, mark] = useState(false);
  const running = useRef(false);
  const [expanded, setExpanded] = useState("");
  function choose(d?: Draft) {
    pick(d?.id || "");
    edit(d?.fields || empty);
    mark(false);
    show(undefined);
    change("");
  }
  async function act(action: string, params: Record<string, unknown> = {}) {
    if (running.current) return;
    running.current = true;
    lock(true);
    report("");
    show(undefined);
    const request = {
      provider,
      version: view?.version ?? null,
      operation: { action, ...params },
    };
    const read = () =>
      invoke<View>("board_action", {
        folder,
        request: { provider, version: null, operation: { action: "show" } },
      });
    try {
      const v = await invoke<View>("board_action", { folder, request });
      setView(v);
      map(v.connection?.map || initial);
      if (v.selected && action !== "preview")
        choose(v.drafts.find((d) => d.id === v.selected));
      else if (selected && !dirty && action !== "preview")
        choose(v.drafts.find((d) => d.id === selected));
      show(v.preview);
    } catch (e) {
      report(String(e));
      if (action === "show") setView(undefined);
      if (action !== "show")
        try {
          const fresh = await read();
          setView(fresh);
          if (!dirty && selected)
            choose(fresh.drafts.find((d) => d.id === selected));
        } catch {
          setView(undefined);
        }
    } finally {
      running.current = false;
      lock(false);
    }
  }
  useEffect(() => {
    void act("show");
  }, []);
  const d = view?.drafts.find((d) => d.id === selected);
  const c = view?.connection;
  const cards = view?.cards || [];
  const matches = (id: string, t: string) =>
    (id + " " + t).toLowerCase().includes(query.trim().toLowerCase());
  const pendingCard = cards.find((x) => x.id === view?.pending?.id);
  const blocked = busy || dirty;
  const missing =
    (checks ?? view?.readiness)?.filter((c) => c.estado === "bloqueado") ?? [];
  const hold = missing.length > 0 || (!!refresh && !checks);
  return (
    <>
      {error && <section role="alert">{error}</section>}
      <div className="buttons">
        <button disabled={blocked} onClick={() => act("show")}>
          Recarregar
        </button>
        {c && (
          <button disabled={blocked} onClick={() => act("sync")}>
            {view?.more ? "Próxima página" : "Sincronizar"}
          </button>
        )}
        {busy && <small role="status">Consultando…</small>}
      </div>
      {view && (
        <>
          {view.aviso && <section role="status">{view.aviso}</section>}
          <details>
            <summary>
              Privacidade ·{" "}
              {view.encrypted ? "Cache cifrado" : "Armazenamento local"}
            </summary>
            {provider === "local" && !view.encrypted && (
              <>
                <p>
                  Rascunhos sem criptografia própria. A proteção usa o cofre do
                  sistema e exige a chave para todas as leituras futuras.
                </p>
                <button disabled={blocked} onClick={() => act("protect")}>
                  Cifrar rascunhos no cofre
                </button>
              </>
            )}
            {c && (
              <>
                <p>
                  A cópia de leitura expira no próximo acesso após{" "}
                  {view.retention_days ?? 30} dias sem atualização. Rascunhos
                  importados, confirmações e envios pendentes são preservados.
                </p>
                <label>
                  Retenção do cache em dias
                  <input
                    type="number"
                    min="1"
                    max="365"
                    value={retention}
                    onChange={(e) => keep(e.target.value)}
                  />
                </label>
                <button
                  disabled={
                    blocked ||
                    !Number.isInteger(+retention) ||
                    +retention < 1 ||
                    +retention > 365
                  }
                  onClick={() => act("retention", { days: +retention })}
                >
                  Aplicar retenção
                </button>
              </>
            )}
          </details>
          {provider !== "local" && (
            <details key={String(!!c)} open={!c}>
              <summary>
                {c ? c.name + " · " + c.map.group : "Conectar fonte"}
              </summary>
              <p>
                Mapeie pelos IDs do provedor. Campos ausentes podem ser
                completados localmente.
              </p>
              {provider === "monday" && (
                <small>
                  Configure o acesso pelo cofre da CLI com o perfil @monday.
                </small>
              )}
              <div className="mapping">
                {(Object.keys(initial) as (keyof typeof initial)[]).map((k) => (
                  <label key={k}>
                    {mapLabels[k]}
                    <input
                      disabled={blocked}
                      value={mapping[k]}
                      onChange={(e) => map({ ...mapping, [k]: e.target.value })}
                    />
                  </label>
                ))}
              </div>
              <button
                disabled={blocked || !mapping.board}
                onClick={() => act("connect", { mapping })}
              >
                Testar e vincular em leitura
              </button>
            </details>
          )}
          {c && (
            <>
              <p>
                Conta {c.account} · Usuário {c.user} ·{" "}
                {c.write ? "Escrita habilitada" : "Somente leitura"}
              </p>
              <small>
                Última sincronização{" "}
                {view.last_sync
                  ? new Date(view.last_sync * 1000).toLocaleString("pt-BR")
                  : "pendente"}{" "}
                · {view.calls} chamadas · {view.bytes} bytes
              </small>
              {view.stale && (
                <section>
                  Dados desatualizados. Sincronize todas as páginas antes de
                  importar.
                </section>
              )}
              {view.retry_at > Date.now() / 1000 && (
                <p>
                  Tente novamente após{" "}
                  {new Date(view.retry_at * 1000).toLocaleTimeString("pt-BR")}.
                </p>
              )}
              {!!c.missing.length && (
                <p>Campos indisponíveis · {c.missing.join(", ")}</p>
              )}
              {c.can_publish && (
                <button
                  disabled={blocked}
                  onClick={() => act("enable", { write: !c.write })}
                >
                  {c.write
                    ? "Desativar escrita"
                    : "Habilitar escrita de status"}
                </button>
              )}
              {view.pending && (
                <section>
                  Resultado pendente · {view.pending.id} → {view.pending.to}
                  <button disabled={blocked} onClick={() => act("reconcile")}>
                    Conferir sem reenviar
                  </button>
                  {pendingCard &&
                    !view.stale &&
                    pendingCard.status !== view.pending.to && (
                      <button
                        disabled={blocked}
                        onClick={() =>
                          act("keep_remote", { revision: pendingCard.revision })
                        }
                      >
                        Manter status remoto · {pendingCard.status}
                      </button>
                    )}
                </section>
              )}
              {view.last_receipt && (
                <p role="status">
                  Confirmado na origem · {view.last_receipt.id} →{" "}
                  {view.last_receipt.to}
                </p>
              )}
            </>
          )}
          <div className="taskgrid">
            <div>
              <h2>Tarefas · {view.drafts.length}</h2>
              <button disabled={blocked} onClick={() => choose()}>
                Nova tarefa local
              </button>
              {view.drafts
                .filter((x) => matches(x.id, x.fields.title))
                .map((x) => (
                  <button
                    key={x.id}
                    aria-pressed={selected === x.id}
                    disabled={blocked}
                    onClick={() => choose(x)}
                  >
                    {x.fields.title || "Sem título"}
                    <small>
                      {x.stage} ·{" "}
                      {x.origin
                        ? cards.find((card) => card.id === x.origin)?.status ||
                          "origem indisponível"
                        : "local"}
                    </small>
                  </button>
                ))}
              {c && <h2>Na origem · {cards.length}</h2>}
              {cards
                .filter((x) => matches(x.id, x.fields.title))
                .map((x) => (
                  <details
                    key={x.id}
                    open={expanded === x.id}
                    onToggle={(e) => {
                      if (e.currentTarget.open) setExpanded(x.id);
                    }}
                  >
                    <summary>
                      {x.fields.title} · {x.status}
                    </summary>
                    <small>
                      {x.id} · {x.revision.slice(0, 12)}
                    </small>
                    <p>{x.fields.objective}</p>
                    <p>{x.fields.acceptance}</p>
                    <button
                      disabled={blocked || view.stale}
                      onClick={() => act("import", { id: x.id })}
                    >
                      {view.drafts.some((t) => t.origin === x.id)
                        ? "Reimportar mantendo ajustes locais"
                        : "Importar"}
                    </button>
                  </details>
                ))}
            </div>
            <div>
              <h2>{d ? "Refinar tarefa" : "Criar tarefa"}</h2>
              {d?.origin && (
                <p>
                  Origem {d.origin} ·{" "}
                  {cards.find((x) => x.id === d.origin)?.status} · Entrega{" "}
                  {d.stage}
                </p>
              )}
              {(Object.keys(empty) as (keyof Fields)[]).map((k) => (
                <label key={k}>
                  {labels[k]}
                  <textarea
                    rows={k === "title" || k === "owner" ? 1 : 2}
                    disabled={busy}
                    value={fields[k]}
                    onChange={(e) => {
                      mark(true);
                      show(undefined);
                      edit({ ...fields, [k]: e.target.value });
                    }}
                  />
                </label>
              ))}
              <div className="buttons">
                <button
                  className="primary"
                  disabled={busy || !dirty}
                  onClick={() => act("save", { id: selected || null, fields })}
                >
                  Salvar e validar
                </button>
                {dirty && (
                  <button disabled={busy} onClick={() => choose(d)}>
                    Descartar edição
                  </button>
                )}
                {d && (
                  <button
                    disabled={blocked || hold || d.stage !== "pronta"}
                    onClick={() => act("start", { id: d.id })}
                  >
                    Iniciar tarefa
                  </button>
                )}
              </div>
              {hold && (
                <div role="status" className="waiting">
                  <b>Início bloqueado pelo repositório</b>
                  {missing.map((c) => (
                    <p key={c.item}>{c.proximo}</p>
                  ))}
                  <button
                    disabled={busy}
                    onClick={() => (refresh ? refresh() : void act("show"))}
                  >
                    Revalidar projeto
                  </button>
                </div>
              )}
              {d && !dirty && d.questions.map((q) => <p key={q}>{q}</p>)}
              {!hold &&
                d?.stage === "iniciada" &&
                !blocked &&
                (runs.length ? (
                  <Delegate
                    sent={sent}
                    key={JSON.stringify([d.id, view.version, runs])}
                    runs={runs}
                    provider={provider}
                    id={d.id}
                    version={view.version}
                  />
                ) : (
                  <small>
                    Pronta para delegar pela CLI com octryx board delegar.
                    Nenhum agente foi iniciado.
                  </small>
                ))}
              {c?.write && d?.origin && !view.pending && (
                <>
                  <label>
                    Novo status na origem
                    <input
                      disabled={blocked}
                      value={status}
                      onChange={(e) => {
                        change(e.target.value);
                        show(undefined);
                      }}
                    />
                  </label>
                  {preview ? (
                    <section>
                      <strong>
                        {provider} · {c.name} / {c.map.group} · {preview.id}
                      </strong>
                      <p>
                        {preview.from} → {preview.to}
                      </p>
                      <button
                        disabled={blocked}
                        onClick={() => show(undefined)}
                      >
                        Cancelar
                      </button>
                      <button
                        disabled={blocked}
                        onClick={(event) =>
                          event.detail <= 1 &&
                          act("publish", {
                            id: d.id,
                            status,
                            confirmation: preview.confirmation,
                          })
                        }
                      >
                        Confirmar publicação
                      </button>
                    </section>
                  ) : (
                    <button
                      disabled={blocked || !status || view.stale}
                      onClick={() => act("preview", { id: d.id, status })}
                    >
                      Revisar publicação
                    </button>
                  )}
                </>
              )}
            </div>
          </div>
        </>
      )}
    </>
  );
}

function Delegate({
  sent: onSent,
  runs,
  provider,
  id,
  version,
}: {
  runs: string[];
  provider: string;
  id: string;
  version: number;
} & Embedded) {
  const [run, setRun] = useState(runs[0]);
  const [paths, setPaths] = useState("");
  const [delivery, setDelivery] = useState("");
  const [deps, setDeps] = useState("");
  const [checks, setChecks] = useState("");
  const [resources, setResources] = useState("");
  const split = (text: string) => text.split(/[,\s]+/).filter(Boolean);
  const [busy, lock] = useState(false);
  const [proof, review] = useState<{ confirmation: string; task: unknown }>();
  const [message, report] = useState("");
  const [sent, finish] = useState(false);
  async function submit() {
    if (busy || sent) return;
    lock(true);
    report("");
    try {
      const response = await invoke<{
        confirmation: string;
        task: unknown;
        task_id?: string;
      }>("board_handoff", {
        input: {
          run,
          id,
          version,
          provider,
          delivery_id: delivery.trim() || null,
          depends_on: split(deps),
          resources: split(resources),
          checks: checks.split("\n").map((c) => c.trim()).filter(Boolean),
          paths: paths
            .split("\n")
            .map((p) => p.trim())
            .filter(Boolean),
          confirmation: proof?.confirmation ?? null,
        },
      });
      if (response.task_id) {
        report("Tarefa registrada na equipe · " + response.task_id);
        finish(true);
        onSent?.(response.task_id, run, delivery.trim());
        review(undefined);
      } else review(response);
    } catch (e) {
      review(undefined);
      report(String(e));
    } finally {
      lock(false);
    }
  }
  return (
    <section>
      <strong>Delegar à equipe</strong>
      {!sent && (
        <>
          <label>
            Execução ativa
            <select
              disabled={busy}
              value={run}
              onChange={(e) => {
                setRun(e.target.value);
                review(undefined);
              }}
            >
              {runs.map((r) => (
                <option key={r}>{r}</option>
              ))}
            </select>
          </label>
          <label>
            Caminhos permitidos, um por linha
            <textarea
              disabled={busy}
              value={paths}
              placeholder="src/**"
              onChange={(e) => {
                setPaths(e.target.value);
                review(undefined);
              }}
            />
          </label>
          <label>
            ID da entrega (opcional)
            <input
              placeholder="ex. fatura-2027"
              maxLength={64}
              disabled={busy}
              value={delivery}
              onChange={(e) => {
                setDelivery(e.target.value);
                review(undefined);
              }}
            />
          </label>
          <p>Repita o ID em outra execução deste projeto para reunir tarefas e dependências.</p>
          <label>
            Dependências (IDs separados por vírgula)
            <input
              disabled={busy}
              value={deps}
              onChange={(e) => {
                setDeps(e.target.value);
                review(undefined);
              }}
            />
          </label>
          <label>
            Recursos exclusivos
            <input
              placeholder="db:users, port:8080"
              disabled={busy}
              value={resources}
              onChange={(e) => {
                setResources(e.target.value);
                review(undefined);
              }}
            />
          </label>
          <label>
            Comandos de validação locais, um por linha
            <textarea
              disabled={busy}
              value={checks}
              onChange={(e) => {
                setChecks(e.target.value);
                review(undefined);
              }}
            />
          </label>
          <p>Autorize apenas comandos que você verificou. O texto do card não será executado.</p>
          {proof ? (
            <>
              <pre>{JSON.stringify(proof.task, null, 2)}</pre>
              <button disabled={busy} onClick={() => review(undefined)}>
                Cancelar delegação
              </button>
              <button
                disabled={busy}
                onClick={(e) => {
                  if (e.detail <= 1) void submit();
                }}
              >
                Confirmar delegação
              </button>
            </>
          ) : (
            <button disabled={busy || !paths.trim() || !checks.trim()} onClick={submit}>
              Revisar delegação
            </button>
          )}
        </>
      )}
      {message && <p role="status">{message}</p>}
    </section>
  );
}
