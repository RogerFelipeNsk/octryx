import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { RequestInfo, type Approval, type Board, type Row } from "./board";
export type Review = { request: Approval; late: boolean } | { run: Row };
type Action = "approve" | "deny" | "resume" | "end";
export const expired = (a: Approval) =>
  a.waiting_decision || Date.parse(a.expires_at) <= Date.now();
const names = {
  approve: "Aprovar",
  deny: "Negar",
  resume: "Retomar",
  end: "Encerrar",
};
const results = {
  approve: "Aprovação registrada",
  deny: "Negativa registrada",
  resume: "Execução retomada",
  end: "Execução encerrada",
};
export function PauseInfo({ run: r }: { run: Row }) {
  const minutes = r.paused_at
    ? Math.max(0, Math.floor((Date.now() - Date.parse(r.paused_at)) / 60000))
    : 0;
  return (
    <article>
      {r.path}
      <code>{r.id}</code>
      {r.profile} ·{" "}
      {r.paused_at
        ? new Date(r.paused_at).toLocaleString("pt-BR") +
          " · há " +
          (minutes < 60 ? minutes + " min" : Math.floor(minutes / 60) + " h")
        : "Sem checkpoint"}
      <p>
        Tarefas no checkpoint ·{" "}
        {r.checkpoint_tasks?.join(", ") || "Nenhuma registrada"}
      </p>
      {r.unconfined && <strong>Atenção · lead sem sandbox do Octryx.</strong>}
    </article>
  );
}

export function Confirmation({
  review,
  board,
  connected,
  close,
  finish,
}: {
  review: Review;
  board: Board;
  connected: boolean;
  close: () => void;
  finish: (message: string, confirmed: boolean) => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const lock = useRef(false);
  const [busy, setBusy] = useState(false);
  const [read, setRead] = useState(false);
  const [choice, choose] = useState<Action>();
  const [time, setTime] = useState(Date.now);
  const a = "request" in review ? review.request : undefined;
  const r = "run" in review ? review.run : undefined;
  const latest = a
    ? board.approvals.find((x) => x.approval_id === a.approval_id)
    : board.runs.find((x) => x.id === r?.id);
  const stale =
    !connected ||
    JSON.stringify(latest) !== JSON.stringify(a ?? r) ||
    ("late" in review &&
      review.late !==
        (review.request.waiting_decision ||
          Date.parse(review.request.expires_at) <= time));
  function check() {
    const el = panel.current;
    if (el && el.scrollHeight - el.scrollTop - el.clientHeight < 3)
      setRead(true);
  }
  useEffect(() => {
    const d = dialog.current!;
    d.showModal();
    check();
    const clock = window.setInterval(() => setTime(Date.now()), 500);
    return () => {
      clearInterval(clock);
      d.close();
    };
  }, []);
  async function confirm() {
    if (!choice || stale || lock.current || !read) return;
    lock.current = true;
    setBusy(true);
    try {
      let divergences = 0;
      if ("request" in review)
        await invoke("decide", { ...review, approve: choice === "approve" });
      else
        divergences = await invoke<number>("change_pause", {
          review: review.run,
          action: choice,
        });
      finish(
        results[choice] +
          " · " +
          (a?.approval_id ?? r?.id) +
          (divergences
            ? " · " + divergences + " divergências. Confira a execução."
            : ""),
        true,
      );
    } catch (e) {
      finish(
        String(e) === "forbidden"
          ? "Ação reservada ao operador."
          : "Resultado não confirmado. Confira o estado atualizado antes de agir. Nenhum reenvio automático.",
        false,
      );
    }
  }
  return (
    <dialog
      ref={dialog}
      aria-labelledby="review-title"
      onCancel={(e) => {
        e.preventDefault();
        if (!busy) close();
      }}
    >
      <h2 id="review-title">
        {choice ? names[choice] + "?" : "Revisar " + (a ? "pedido" : "pausa")}
      </h2>
      <div className="review" tabIndex={0} ref={panel} onScroll={check}>
        {a && <RequestInfo request={a} />}
        {r && <PauseInfo run={r} />}
        {r && (
          <p>
            Encerrar é definitivo e pode remover checkpoints e worktrees
            elegíveis. Retomar reinicia a equipe com a configuração salva.
          </p>
        )}
        {"late" in review && review.late && (
          <strong>
            Hook expirado. Aprovar pode liberar uma nova tentativa uma única vez
            por até 30 minutos. O comando não será repetido pela central.
          </strong>
        )}
      </div>
      {stale ? (
        <p role="alert">O estado mudou. Feche e revise novamente.</p>
      ) : !read ? (
        <p>Role até o final para decidir.</p>
      ) : null}
      <div className={choice ? "buttons confirm" : "buttons"}>
        <button onClick={close} disabled={busy}>
          Cancelar
        </button>
        {choice ? (
          <button
            className={choice === "end" ? "danger" : "primary"}
            disabled={busy || stale}
            onClick={(e) => {
              if (e.detail < 2) void confirm();
            }}
          >
            {busy ? "Aguardando…" : "Confirmar · " + names[choice]}
          </button>
        ) : (
          ((a ? ["deny", "approve"] : ["end", "resume"]) as Action[]).map(
            (x) => (
              <button
                key={x}
                disabled={
                  stale ||
                  !read ||
                  (x === "approve" &&
                    (!a?.command.trim() || a.command_truncated))
                }
                className={x === "end" ? "danger" : "primary"}
                onClick={() => choose(x)}
              >
                {names[x]}
              </button>
            ),
          )
        )}
      </div>
    </dialog>
  );
}
