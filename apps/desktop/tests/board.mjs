// Da raiz do repositório, compile a CLI com cargo build -p octryx-cli.
// Em apps/desktop, rode npm run build && node tests/board.mjs.
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer } from "node:net";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { chromium } from "playwright-core";

const projectA = "/demo/a/Octryx";
const projectB = "/demo/b/Octryx";
const agent = {
  id: "lead-01",
  role: "lead",
  profile: "demo",
  state: { state: "busy" },
  model: "demo-model",
  task_id: "task-01",
  activity: { last_signal: "terminal_wait", signal_age_ms: 42000 },
};
const active = {
  id: "run-01",
  path: projectA,
  status: "ACTIVE",
  agents: [agent],
  tasks: [
    {
      id: agent.task_id,
      status: "IN_PROGRESS",
      round: 1,
      owner: agent.id,
      orphan: false,
    },
  ],
  checkpoint_tasks: [],
  unconfined: false,
};
const paused = Array.from({ length: 32 }, (_, i) => ({
  id: "run-paused-" + i,
  path: i === 0 ? projectA : projectB,
  status: "PAUSED",
  agents: [],
  tasks: [],
  checkpoint_tasks: [],
  unconfined: false,
  paused_at: "2026-10-01T00:00:00Z",
  profile: "demo",
}));
const board = { runs: [active, ...paused], approvals: [] };
const pending = {
  approval_id: "apr-01",
  role: "lead",
  session_id: agent.id,
  task_id: agent.task_id,
  tool: "Bash",
  rule: "review-01",
  targets: ["demo.md"],
  workdir: projectA,
  command: "cat demo.md",
  command_truncated: true,
  summary: "ler documento",
  requested_at: "2026-09-01T00:00:00Z",
  expires_at: "2099-06-15T12:00:00Z",
  waiting_decision: false,
};

// A TUI usa o próprio código para calcular a fila a partir da mesma carga sintética.
async function cliCounts() {
  const temp = await mkdtemp("/tmp/octryx-ui-");
  const server = createServer(async (socket) => {
    const lines = createInterface({ input: socket });
    for await (const line of lines) {
      const { id, method } = JSON.parse(line);
      const result = {
        "run.list": board.runs.map((r) => ({
          run_id: r.id,
          status: r.status,
          workdir: r.path,
          lead_session_id: agent.id,
          sessions: r.agents.map((a) => a.id),
        })),
        "run.inspect": {
          run_id: active.id,
          status: active.status,
          lead: agent.id,
          sessions: active.agents,
          tasks: active.tasks,
        },
        "approval.list": { pending: board.approvals },
      }[method];
      assert.ok(result, method);
      socket.write(JSON.stringify({ jsonrpc: "2.0", id, result }) + "\n");
    }
  });
  try {
    server.listen(temp + "/octryxd.sock");
    await once(server, "listening");
    const binary =
      process.env.OCTRYX_TEST_CLI ||
      fileURLToPath(new URL("../../../target/debug/octryx", import.meta.url));
    const { stdout } = await promisify(execFile)(
      binary,
      ["--data-dir", temp, "monitor", "--once"],
      { timeout: 10000 },
    );
    return [
      Number(stdout.match(/(\d+) pendências/u)?.[1]),
      stdout.match(/◆ .*  ACTIVE  /gu)?.length ?? 0,
      stdout.match(/◆ .*  PAUSED  /gu)?.length ?? 0,
    ];
  } finally {
    server.close();
    await rm(temp, { recursive: true, force: true });
  }
}

const browser = await chromium.launch({
  channel: process.env.PLAYWRIGHT_CHANNEL || "chrome",
});
try {
  const page = await browser.newPage({
    viewport: { width: 1100, height: 720 },
  });
  const faults = [];
  page.setDefaultTimeout(4000);
  page.on("pageerror", (err) => faults.push(err.message));
  await page.route("**/*", (route) => {
    const url = new URL(route.request().url());
    if (
      url.origin !== "http://octryx.test" ||
      !/^\/(assets\/[\w.-]+)?$/.test(url.pathname)
    )
      return route.abort();
    const file = url.pathname === "/" ? "index.html" : url.pathname.slice(1);
    return route.fulfill({
      path: fileURLToPath(new URL("../dist/" + file, import.meta.url)),
    });
  });
  await page.addInitScript(() => {
    window.isTauri = true;
    let key = 0;
    window.__TAURI_INTERNALS__ = {
      transformCallback: () => ++key,
      invoke: (name, args) => {
        if (name !== "watch") throw Error(name);
        window.next = (rows) => args.updates.onmessage(rows);
        return new Promise((_, reject) => {
          window.disconnect = () => reject("offline");
        });
      },
    };
  });
  await page.goto("http://octryx.test/");
  await page.waitForFunction(() => typeof window.next === "function");
  const push = () => page.evaluate((rows) => window.next(rows), board);
  const tab = (name) => page.locator("nav button").filter({ hasText: name });
  const totals = async (expected) => {
    const labels = ["Fila", "Equipe", "Pausadas"];
    for (const [i, label] of labels.entries()) {
      await tab(label)
        .locator("span")
        .getByText(String(expected[i]), { exact: true })
        .waitFor();
    }
  };
  const project = page.getByRole("combobox", { name: "Projeto" });
  await push();
  await tab("Fila").click();
  await page.getByText("Nenhuma intervenção pendente").waitFor();
  assert.deepEqual(await cliCounts(), [0, 1, 32]);
  await totals([0, 1, 32]);
  await project.selectOption(projectB);
  await totals([0, 0, 31]);
  await tab("Pausadas").press("Enter");
  await page.locator("summary").first().waitFor();
  assert.equal(await page.locator("summary").count(), 31);
  await project.selectOption(projectA);
  await totals([0, 1, 1]);
  await page.getByRole("searchbox").fill("run-paused-0");
  await page.locator("summary").press("Enter");
  await page.getByText("run-paused-0", { exact: true }).waitFor();
  console.log(
    "D04 · TUI e Desktop com 0 pendências, 1 ativa, 32 pausadas e pastas homônimas distintas.",
  );

  await tab("Equipe").press("Enter");
  await page.locator("summary").press("Enter");
  const details = page.locator("details[open]");
  for (const text of [
    "lead",
    "demo-model",
    "task-01",
    "terminal_wait",
    "42 s",
    "lead-01",
  ])
    assert.ok((await details.innerText()).includes(text), text);
  active.agents = [{ ...agent, id: "worker-02", role: "worker", model: null }];
  active.tasks[0].owner = "worker-02";
  await push();
  await page
    .getByText(/Modelo configurado · Não informado/)
    .first()
    .waitFor();
  assert.match(await details.innerText(), /worker-02/);
  assert.doesNotMatch(await details.innerText(), /lead-01|demo-model/);
  await project.selectOption(projectB);
  await page.getByText("Nenhuma execução nesta categoria.").waitFor();
  assert.equal(await page.locator("details").count(), 0);
  console.log(
    "D05 · Troca do agente, modelo ausente e filtro sem dados da pasta anterior.",
  );

  active.agents = [{ ...agent, state: { state: "needs_attention" } }];
  active.tasks[0].owner = agent.id;
  active.tasks[0].status = "BLOCKED";
  board.approvals = [pending];
  await push();
  await totals([0, 0, 31]);
  await project.selectOption("");
  assert.deepEqual(await cliCounts(), [2, 1, 32]);
  await totals([2, 1, 32]);
  await tab("Fila").press("Enter");
  const approval = page.locator("details").filter({ hasText: "Aprovação" });
  await approval.locator("summary").press("Enter");
  for (const field of [
    "apr-01",
    "lead-01",
    "task-01",
    projectA,
    "review-01",
    "demo.md",
    "2099",
    "cat demo.md",
    "Comando incompleto",
  ])
    assert.ok((await approval.innerText()).includes(field), field);
  assert.equal(
    await approval
      .locator("button:enabled")
      .filter({ hasText: "Aprovar" })
      .count(),
    0,
  );
  const blocked = page
    .locator("details")
    .filter({ hasText: "Tarefa bloqueada" });
  await blocked.locator("summary").press("Space");
  assert.match(await blocked.innerText(), /Rodada 1/);
  if (process.env.OCTRYX_BENCH) {
    await project.selectOption("");
    await page.getByRole("searchbox").fill("");
    await tab("Equipe").click();
    for (const [projects, agents, tasks] of [
      [1, 3, 10],
      [5, 15, 200],
      [20, 50, 2000],
    ]) {
      const metric = await page.evaluate(
        async ({ projects, agents, tasks, active, agent }) => {
          const runs = Array.from({ length: projects }, (_, i) => ({
            ...active,
            path: "/demo/project-" + i,
            id: "run-" + i,
            tasks: [],
            agents: [],
          }));
          for (let i = 0; i < agents; i++) {
            runs[i % projects].agents.push({
              ...agent,
              id: "agent-" + i,
              task_id: "task-" + i,
            });
          }
          for (let i = 0; i < tasks; i++) {
            const run = runs[i % projects];
            run.tasks.push({
              ...active.tasks[0],
              id: "task-" + i,
              owner: run.agents[0].id,
            });
          }
          const samples = [];
          for (let n = 0; n <= 40; n++) {
            runs[0].path = "/demo/current-" + n;
            const snapshot = structuredClone({ runs, approvals: [] });
            const start = performance.now();
            window.next(snapshot);
            while (
              document.querySelector("summary b")?.textContent !==
              "current-" + n
            ) {
              if (performance.now() - start > 3000)
                throw Error("snapshot ausente");
              await new Promise(requestAnimationFrame);
            }
            await new Promise(requestAnimationFrame);
            if (n) samples.push(performance.now() - start);
          }
          return samples.sort((a, b) => a - b)[37];
        },
        { projects, agents, tasks, active, agent },
      );
      console.log(projects, agents, tasks, "p95 (ms)", metric.toFixed(1));
    }
  }
  await page.evaluate(() => window.disconnect());
  await page.getByText("Dados desatualizados").waitFor();
  await page.getByText("Sem conexão").waitFor();
  assert.deepEqual(faults, []);
  console.log(
    "D06 · Aprovação e bloqueio pelo teclado, sem duplicar atenção, comando truncado protegido e estado desconectado visível.",
  );
} finally {
  await browser.close();
}
