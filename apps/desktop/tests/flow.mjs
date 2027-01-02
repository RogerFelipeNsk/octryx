// Em apps/desktop, rode npm run build && node tests/flow.mjs.
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";

const at = (min) => new Date(Date.UTC(2026, 11, 1, 10, min)).toISOString();
const log = (...list) =>
  list.reverse().map(([kind, min, round = 1]) => ({ kind, at: at(min), round }));
const base = {
  goal: "Somar a fatura",
  limits: { max_rounds: 3, max_total_minutes: 120 },
  criteria: ["2+2=4", "Sem regressão"],
  resources: [],
  paths: ["src/**"],
  depends_on: [],
  issues: [],
  base: "abc98765",
  checks: 2,
  reserved: false,
  planned: true,
};
const nodes = [
  {
    ...base,
    id: "T-1",
    status: "APPROVED",
    ready: true,
    round: 2,
    rounds_total: 2,
    commit: "cafe1234",
    reviewer: "auditor",
    history: log(
      ["created", 0],
      ["started", 1],
      ["submitted", 6],
      ["checks.passed", 7],
      ["changes_requested", 9],
      ["started", 9, 2],
      ["submitted", 12, 2],
      ["checks.passed", 13, 2],
      ["approved", 15, 2],
    ),
  },
  {
    ...base,
    id: "T-2",
    status: "CHANGES_REQUESTED",
    worker: { id: "w1", worktree: "/demo/.octryx/worktrees/w1", profile: "helium" },
    ready: false,
    round: 1,
    rounds_total: 1,
    checks: 0,
    // Sete horas depois: o intervalo vazio não pode esconder as tarefas.
    history: log(
      ["created", 430],
      ["started", 431],
      ["submitted", 436],
      ["checks.failed", 437],
    ),
  },
];
const test = (command, ok, output) => ({
  command,
  ok,
  code: ok ? 0 : 1,
  ms: 1200,
  timed_out: false,
  output,
});
const verdict = (approved, summary) => ({ by: "auditor", approved, summary, items: [] });
const round = (number, passed, tests, review = null) => ({
  round: number,
  passed,
  tests,
  outside: [],
  sensitive: [],
  review,
});
const evidence = {
  "T-1": {
    commit: "cafe1234",
    subject: "Somar a fatura",
    files: [
      { path: "src/soma.rs", added: 1, removed: 0, patch: "@@ -0,0 +1 @@\n+2+2=4", hidden_lines: 0 },
    ],
    hidden_files: 0,
    rounds: [
      round(1, true, [test("cargo test", true, "ok")], verdict(false, "Falta o total")),
      round(2, true, [test("cargo test", true, "ok")], verdict(true, "Soma conferida")),
    ],
  },
  "T-2": {
    commit: null,
    subject: null,
    files: null,
    hidden_files: 0,
    rounds: [
      round(1, false, [
        test("cargo test --test formato", true, "ok"),
        test("cargo test --test soma", false, "esperado 4, recebido 5"),
      ]),
    ],
  },
};
const run = { tasks: [], checkpoint_tasks: [], unconfined: false };
const board = {
  approvals: [],
  // Mesma ordem do daemon: as pausadas vêm antes das ativas.
  runs: [
    { ...run, id: "run-parada", path: "/demo/velho", status: "PAUSED", agents: [] },
    {
      ...run,
      id: "run-ativa",
      path: "/demo/atual",
      status: "ACTIVE",
      agents: [
        { id: "lead-1", role: "lead", profile: "maestro", state: { state: "idle" } },
      ],
    },
  ],
};

// O worker da T-2 parou em um comando que só a pessoa pode liberar.
const folder = nodes[1].worker.worktree;
const request = {
  approval_id: "apr-1",
  session_id: "w1",
  role: "worker",
  tool: "run_command",
  workdir: folder,
  command: "git checkout cafe1234 -- src/soma.rs",
  command_truncated: false,
  rule: "git checkout --",
  targets: [folder + "/src/soma.rs"],
  task_id: "T-2",
  expires_at: "2020-01-01T00:00:00Z",
  waiting_decision: true,
};
const asking = {
  approvals: [request],
  runs: board.runs.map((r) =>
    r.status === "ACTIVE"
      ? {
          ...r,
          agents: [
            ...r.agents,
            { id: "w1", role: "worker", profile: "helium", model: "flash", task_id: "T-2", state: { state: "idle" } },
          ],
        }
      : r,
  ),
};
const activity = [
  { at: at(440), tool: "run_command", text: request.command, action: "ask" },
  { at: at(439), tool: "edit_file", text: folder + "/src/soma.rs", action: "allow" },
];

const browser = await chromium.launch({
  channel: process.env.PLAYWRIGHT_CHANNEL || "chrome",
});
try {
  const page = await browser.newPage({ viewport: { width: 1100, height: 720 } });
  const faults = [];
  page.setDefaultTimeout(4000);
  page.on("pageerror", (err) => faults.push(err.message));
  await page.route("**/*", (route) => {
    const { pathname } = new URL(route.request().url());
    const file = pathname === "/" ? "index.html" : pathname.slice(1);
    return route.fulfill({
      path: fileURLToPath(new URL("../dist/" + file, import.meta.url)),
    });
  });
  await page.addInitScript(
    ([board, nodes, evidence, asking, activity]) => {
      window.isTauri = true;
      window.__TAURI_INTERNALS__ = {
        transformCallback: () => 1,
        invoke: async (name, args) => {
          if (name === "watch") {
            const mode = sessionStorage.asking;
            if (mode === "terminal") {
              asking.approvals = [];
              asking.runs[1].agents[1].state.state = "needs_attention";
            }
            if (mode === "outra") {
              const [old, now] = asking.runs;
              old.status = "ACTIVE";
              old.agents = [now.agents.pop()];
              asking.approvals[0].task_id = null;
              old.agents[0].task_id = null;
            }
            args.updates.onmessage(mode ? asking : board);
            return new Promise(() => {});
          }
          if (name === "delivery")
            return {
              run: args.run,
              delivery_id: null,
              status: "ACTIVE",
              usage: null,
              nodes: window.many
                ? Array.from({ length: window.many }, (_, i) => ({
                    ...nodes[i % 2],
                    id: "N-" + i,
                  }))
                : args.run === "run-ativa"
                  ? nodes.map((n) =>
                      window.stopped && !n.ready
                        ? {
                            ...n,
                            status: "CANCELLED",
                            history: [
                              { ...n.history[0], kind: "cancelled" },
                              ...n.history,
                            ],
                          }
                        : n,
                    )
                  : [],
            };
          if (name === "evidence") {
            if (window.offline) throw Error("daemon fechado");
            if (args.run !== "run-ativa") throw Error("execução errada");
            return evidence[args.task];
          }
          if (name === "activity") {
            if (args.run !== "run-ativa" || args.session !== "w1")
              throw Error("agente errado");
            return activity;
          }
          if (name === "attach_command")
            return `'/demo/bin/octryx' attach ${args.session}`;
          if (name === "decide") {
            window.decided = args;
            return null;
          }
          if (name === "prerequisites")
            return [{ item: "contexto", estado: "verificado", evidencia: "README.md" }];
          if (name === "board_projects") return [];
          throw Error(name);
        },
      };
    },
    [board, nodes, evidence, asking, activity],
  );
  const arm = (id) => page.locator(`.arm[data-task="${id}"]`);
  const stage = (zone) => page.locator(`.stage[data-zone="${zone}"]`);
  const state = (zone) => stage(zone).getAttribute("data-state");
  const crumbs = page.locator(".crumbs");
  await page.goto("http://octryx.test/");

  // Abre na execução ativa, mesmo com uma pausada e vazia antes dela.
  await page.getByRole("heading", { name: "atual", exact: true }).waitFor();
  await page.getByText("maestro, disponível").waitFor();
  await page
    .getByText("1 tarefa em andamento. 1 em correção e 1 pronta para integrar.")
    .waitFor();

  // Cada tarefa é um braço, e cada etapa é uma ventosa.
  assert.equal(await page.locator(".arm").count(), 2);
  const cups = (id) =>
    arm(id)
      .locator(".cup")
      .evaluateAll((all) => all.map((e) => e.dataset.state));
  assert.deepEqual(await cups("T-1"), [
    "done",
    "done",
    "done",
    "done",
    "done",
    "todo",
  ]);
  assert.deepEqual(await cups("T-2"), [
    "done",
    "now",
    "warn",
    "todo",
    "todo",
    "todo",
  ]);

  // Cada tarefa tem suas fases na ordem em que aconteceram.
  const line = page.locator(".timeline button");
  const phases = (row) =>
    row.locator("[data-phase]").evaluateAll((all) => all.map((e) => e.dataset.phase));
  assert.deepEqual(await phases(line.first()), [
    "wait",
    "build",
    "check",
    "review",
    "fix",
    "check",
    "review",
  ]);
  assert.equal((await phases(line.nth(1))).at(-1), "fix");
  assert.match(await line.first().innerText(), /14 min/);

  // Abrir o braço leva às etapas, e a falha fica a um clique da prova.
  await arm("T-2").locator(".box").click();
  await crumbs.getByText("T-2").waitFor();
  assert.deepEqual(
    [await state("queue"), await state("build"), await state("test")],
    ["done", "now", "warn"],
  );
  assert.equal(await stage("review").getAttribute("role"), null);
  await page.getByRole("button", { name: "Ver por que falhou" }).click();
  await page.getByText("esperado 4, recebido 5").waitFor();
  // O programa que falhou vem primeiro, e o que passou continua na lista.
  const proofs = page.locator(".dive li button");
  assert.match(await proofs.first().innerText(), /soma/);
  assert.equal(await proofs.first().getAttribute("data-state"), "warn");

  // Esc sobe um nível de cada vez.
  await page.keyboard.press("Escape");
  await page.getByText("Caminho até aqui").waitFor();
  await page.keyboard.press("Escape");
  await page.getByText("O que aconteceu").waitFor();
  assert.equal(await crumbs.count(), 1);

  // O teclado percorre o mesmo caminho que o mouse, sem perder o foco.
  const focused = () =>
    page.evaluate(() => {
      const { zone, task } = document.activeElement.dataset;
      return zone ?? task;
    });
  assert.equal(await focused(), "T-2");
  await page.keyboard.press("Enter");
  await crumbs.getByText("T-2").waitFor();
  assert.equal(await focused(), "build");
  await page.keyboard.press("Escape");
  await arm("T-1").locator(".box").waitFor();
  await arm("T-1").focus();
  await page.keyboard.press("Enter");
  await stage("build").focus();
  await page.keyboard.press("Enter");
  await page.getByText("+2+2=4").waitFor();
  await stage("review").focus();
  await page.keyboard.press("Space");
  await page.getByText("Soma conferida").waitFor();
  assert.equal(await page.getByText("Parecer da rodada 1").count(), 1);
  await stage("ready").focus();
  await page.keyboard.press("Enter");
  await page.getByText("Testes e revisão valem para este commit").waitFor();

  // Sem resposta do daemon a tela explica e deixa tentar de novo.
  await page.evaluate(() => (window.offline = true));
  await crumbs.getByRole("button", { name: "Todas as tarefas" }).click();
  await arm("T-2").locator(".box").click();
  await stage("test").locator("rect").click();
  await page.getByText("Não foi possível ler as provas").waitFor();
  await page.evaluate(() => (window.offline = false));
  await page.getByRole("button", { name: "Tentar de novo" }).click();
  await page.getByText("esperado 4, recebido 5").waitFor();

  // Com mais de oito tarefas, o último braço abre o próximo grupo.
  await page.evaluate(() => (window.many = 11));
  await crumbs.getByRole("button", { name: "Todas as tarefas" }).click();
  await page.getByRole("button", { name: "Atualizar plano" }).click();
  const more = page.getByRole("button", { name: /^Mais \d+ tarefas/ });
  await more.waitFor();
  assert.equal(await page.locator(".arm").count(), 8);
  const names = () =>
    page
      .locator(".arm")
      .evaluateAll((all) =>
        all.map((e) => e.dataset.task).filter((id) => id.startsWith("N-")),
      );
  const before = await names();
  await more.locator(".box").click();
  await page.waitForFunction(
    (id) => !document.querySelector(`.arm[data-task="${id}"]`),
    before[0],
  );
  assert.equal(new Set([...before, ...(await names())]).size, 11);
  await page.evaluate(() => (window.many = 0));

  // Tarefas paradas e canceladas aparecem como são, e a prova continua ao alcance.
  await page.evaluate(() => (window.stopped = true));
  await page.getByRole("button", { name: "Atualizar plano" }).click();
  await page
    .getByText("Nenhuma tarefa em andamento. 1 pronta para integrar e 1 cancelada.")
    .waitFor();
  await arm("T-2").locator(".box").click();
  await page.getByRole("heading", { name: /^Cancelada/ }).waitFor();
  await stage("test").locator("rect").click();
  await page.getByText("esperado 4, recebido 5").waitFor();
  await page.evaluate(() => (window.stopped = false));
  await crumbs.getByRole("button", { name: "Todas as tarefas" }).click();
  await page.getByRole("button", { name: "Atualizar plano" }).click();

  // O tema escolhido continua depois de reabrir.
  const theme = () => page.evaluate(() => document.documentElement.dataset.theme);
  assert.equal(await theme(), "light");
  await page.getByRole("button", { name: "Usar tema escuro" }).click();
  await page.reload();
  await page.getByRole("button", { name: "Usar tema claro" }).waitFor();
  assert.equal(await theme(), "dark");

  // O braço que parou avisa, mostra o que o agente fazia e deixa decidir ali mesmo.
  await page.evaluate(() => (sessionStorage.asking = "1"));
  await page.reload();
  await arm("T-2").locator(".what", { hasText: "Espera você" }).waitFor();
  await page.getByRole("button", { name: "1 pedido espera você" }).click();
  await crumbs.getByText("T-2").waitFor();
  const ask = page.getByRole("region", { name: "Pedido de decisão" });
  await ask.getByText("helium parou e espera sua decisão").waitFor();
  assert.equal(await ask.locator("pre").innerText(), request.command);
  const steps = page.locator(".steps li");
  assert.match(await steps.first().innerText(), /Comando[\s\S]*pediu sua decisão/);
  assert.match(await steps.nth(1).innerText(), /Escrita\s+src\/soma\.rs/);
  await ask.getByRole("button", { name: "Revisar e decidir" }).click();
  // A revisão da Fila continua exigindo a leitura até o fim.
  await page.locator(".review").evaluate((el) => (el.scrollTop = el.scrollHeight));
  await page.getByRole("button", { name: "Aprovar", exact: true }).click();
  assert.equal(await page.evaluate(() => window.decided), undefined);
  await page.getByRole("button", { name: "Confirmar · Aprovar" }).click();
  await page.getByText("Aprovação registrada · apr-1").waitFor();
  assert.deepEqual(await page.evaluate(() => window.decided), {
    request,
    late: true,
    approve: true,
  });
  await crumbs.getByText("T-2").waitFor();

  // A pergunta feita no terminal do agente também chega ao braço, com o comando certo.
  await page.evaluate(() => (sessionStorage.asking = "terminal"));
  await page.reload();
  await page.getByRole("button", { name: "1 pedido espera você" }).click();
  const question = page.getByRole("region", { name: "Pergunta no terminal" });
  await question.getByText("'/demo/bin/octryx' attach w1").waitFor();
  await question.getByRole("button", { name: "Copiar comando" }).click();
  await question.getByRole("button", { name: "Copiado" }).waitFor();
  await page.getByText("Worker, esperando você").waitFor();

  // Uma parada em outra execução aparece junto do seletor, e um clique leva até ela.
  await page.evaluate(() => (sessionStorage.asking = "outra"));
  await page.reload();
  await page.getByLabel("Execução da esteira").selectOption("run-ativa");
  const other = page.getByRole("button", { name: /^velho \(parada\), 1 espera você/ });
  await other.waitFor();
  const choices = (name) => page.getByLabel(name, { exact: true }).innerText();
  assert.match(await choices("Execução da esteira"), /⚠ 1 · Ativa, velho/);
  assert.match(await choices("Projeto"), /⚠ 1 · velho/);
  await page.getByLabel("Projeto", { exact: true }).selectOption("/demo/atual");
  await other.click();
  await page.getByRole("heading", { name: "velho", exact: true }).waitFor();
  assert.equal(await page.getByLabel("Execução da esteira").inputValue(), "run-parada");
  await page.getByRole("button", { name: "1 pedido espera você" }).waitFor();
  assert.equal(await other.count(), 0);

  for (const width of [1100, 820, 640]) {
    await page.setViewportSize({ width, height: 720 });
    const extra = await page
      .locator("main")
      .evaluate((el) => el.scrollWidth - el.clientWidth);
    assert.ok(extra <= 0, `tela estoura ${extra}px com ${width}px de largura`);
  }
  assert.deepEqual(faults, []);
  console.log(
    "Esteira · Braços, ventosas, provas, teclado, falha de leitura, grupos, decisão no braço, tema e larguras.",
  );
} finally {
  await browser.close();
}
