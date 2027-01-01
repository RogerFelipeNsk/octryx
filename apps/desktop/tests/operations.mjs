// npm run build && node tests/operations.mjs. O IPC e as preferências são descartáveis.
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";

const browser = await chromium.launch({
  channel: process.env.PLAYWRIGHT_CHANNEL || "chrome",
});
const run = {
  id: "run-a",
  status: "PAUSED",
  path: "/demo/one",
  agents: [],
  tasks: [],
  profile: "demo",
  paused_at: "2026-12-29T21:59:00Z",
  checkpoint_tasks: ["T-45"],
  unconfined: true,
};
const board = { runs: [run], approvals: [] };
try {
  const page = await browser.newPage({
    viewport: { width: 1000, height: 715 },
  });
  page.setDefaultTimeout(4000);
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await page.route("**/*", (route) => {
    const url = new URL(route.request().url());
    if (
      url.origin !== "http://octryx.test" ||
      !/^\/(assets\/[\w.-]+)?$/.test(url.pathname)
    )
      return route.abort();
    return route.fulfill({
      path: fileURLToPath(
        new URL(
          "../dist/" +
            (url.pathname === "/" ? "index.html" : url.pathname.slice(1)),
          import.meta.url,
        ),
      ),
    });
  });
  await page.addInitScript(() => {
    window.isTauri = true;
    window.watches = [];
    window.changes = [];
    window.saves = [];
    window.started = false;
    window.views = {
      global: {
        path: "/demo/config.toml",
        revision: "g1",
        workers: 2,
        workers_source: "default",
        minutes: 45,
        minutes_source: "default",
      },
      "run-a": {
        path: "/demo/one/octryx.toml",
        revision: "p1",
        readiness: [
          {
            item: "validação declarada",
            estado: "bloqueado",
            evidencia: "",
            proximo: "Informe o teste.",
          },
        ],
        workers: 4,
        workers_source: "global",
        minutes: 45,
        minutes_source: "default",
      },
    };
    let id = 0;
    window.__TAURI_INTERNALS__ = {
      transformCallback: () => ++id,
      invoke: (name, args) => {
        switch (name) {
          case "watch":
            window.watches.push(args.notifications);
            window.refresh = (board) => args.updates.onmessage(board);
            return new Promise(() => {});
          case "change_pause":
            window.changes.push(args);
            return Promise.resolve(0);
          case "autostart":
            if (args?.enabled != null) {
              if (window.denied) return Promise.reject("configuration");
              window.started = args.enabled;
            }
            return Promise.resolve(window.started);
          case "settings": {
            const key = args.runId || "global";
            const view = window.views[key];
            if (args.change) {
              const { field, value, revision } = args.change;
              if (revision !== view.revision) return Promise.reject("changed");
              window.saves.push(args);
              view[field] = value;
              view[field + "_source"] = args.runId ? "project" : "global";
              view.revision += "x";
            }
            return Promise.resolve({ ...view });
          }
          default:
            throw Error(name);
        }
      },
    };
  });
  const push = async (b = board) => {
    await page.evaluate((b) => window.refresh(b), b);
    await page.getByText("Conectado", { exact: true }).waitFor();
  };
  const watches = (n) =>
    page.waitForFunction((n) => window.watches.length === n, n);
  const tab = (name) =>
    page.locator("nav button").filter({ hasText: name }).click();
  const button = (name) => page.getByRole("button", { name });
  const dialog = page.getByRole("dialog");
  const option = (name) => dialog.getByRole("button", { name, exact: true });
  const begin = async () => {
    await tab("Pausadas");
    await page.locator("summary").press("Enter");
    await button("Revisar pausa").click();
    const details = await dialog.innerText();
    for (const value of [
      run.id,
      run.path,
      "T-45",
      "sem sandbox",
      "definitivo",
      "worktrees",
    ])
      assert.ok(details.includes(value), value);
    await dialog
      .locator(".review")
      .evaluate((el) => (el.scrollTop = el.scrollHeight));
  };
  const changes = () => page.evaluate(() => window.changes);
  const saves = () => page.evaluate(() => window.saves);
  const open = async () => {
    await page.goto("http://octryx.test/");
    await watches(1);
    await push();
  };
  await open();
  await begin();
  await option("Encerrar").click();
  await push({
    runs: [{ ...run, paused_at: "2026-12-30T08:00:00Z" }],
    approvals: [],
  });
  await dialog.getByRole("alert").waitFor();
  assert.ok(await option("Confirmar · Encerrar").isDisabled());
  await option("Cancelar").click();
  assert.deepEqual(await changes(), []);
  for (const [action, label, status, history] of [
    ["resume", "Retomar", "ACTIVE", "Execução retomada"],
    ["end", "Encerrar", "ENDED", "Execução encerrada"],
  ]) {
    await open();
    await begin();
    await option(label).click();
    assert.deepEqual(await changes(), []);
    await option("Confirmar · " + label).click();
    await watches(2);
    assert.deepEqual(await changes(), [{ review: run, action }]);
    await push({ runs: [{ ...run, status }], approvals: [] });
    await button("Dispensar").click();
    await tab("Histórico");
    await page
      .locator("code")
      .filter({ hasText: history + " · " + run.id })
      .waitFor();
  }
  console.log(
    "D08 · Pausa alterada recusada. Retomar e encerrar exigem confirmação e geram histórico.",
  );
  await open();
  await tab("Configurações");
  const input = page.getByRole("spinbutton");
  const review = button("Revisar alteração");
  const save = button("Confirmar gravação");
  await input.fill("0");
  assert.ok(await review.isDisabled());
  await input.fill("4");
  await review.click();
  await button("Cancelar").click();
  assert.deepEqual(await saves(), []);
  await input.fill("4");
  await review.click();
  await save.click();
  await page.getByText(/Configuração salva/).waitFor();
  await page.getByRole("combobox", { name: "Projeto" }).selectOption(run.path);
  await page.getByText("/demo/one/octryx.toml", { exact: true }).waitFor();
  const diagnostic = page.getByText("Prontidão do projeto · Ação necessária");
  await diagnostic.click();
  await page.getByText("Informe o teste.").waitFor();
  await diagnostic.click();
  await page.getByText("4 · Global", { exact: true }).waitFor();
  await button(/Minutos por rodada/).click();
  await input.fill("37");
  await review.click();
  await page.evaluate(() => {
    window.views["run-a"].revision = "p2";
  });
  await save.click();
  await page.getByText(/O arquivo mudou/).waitFor();
  assert.equal((await saves()).length, 1);
  await button("Recarregar").click();
  await button(/Minutos por rodada/).click();
  await input.fill("37");
  await review.click();
  await save.click();
  await page.getByText("37 · Projeto", { exact: true }).waitFor();
  assert.deepEqual(JSON.parse(JSON.stringify(await saves())), [
    { change: { field: "workers", value: 4, revision: "g1" } },
    { runId: "run-a", change: { field: "minutes", value: 37, revision: "p2" } },
  ]);
  console.log(
    "D09 · Prévia, cancelamento, origens, gravação global e por projeto e conflito de revisão.",
  );
  await button(/Abrir com o sistema/).click();
  await button(/Abrir com o sistema · Ativado/).waitFor();
  await page.evaluate(() => (window.denied = true));
  await button(/Abrir com o sistema/).click();
  await page.getByText(/não permitiu configurar/).waitFor();
  await button(/Notificações de novas pendências/).click();
  await watches(2);
  await push();
  assert.deepEqual(await page.evaluate(() => window.watches), [false, true]);
  await open();
  assert.deepEqual(await page.evaluate(() => window.watches), [true]);
  assert.deepEqual(await changes(), []);
  await page.getByRole("combobox", { name: "Projeto" }).selectOption(run.path);
  await begin();
  await option("Retomar").click();
  await page.evaluate(() => window.dispatchEvent(new Event("octryx-queue")));
  await watches(2);
  await push({ runs: [], approvals: [] });
  await page.getByText("Nenhuma intervenção pendente").waitFor();
  assert.equal(await dialog.count(), 0);
  assert.equal(
    await page.getByRole("combobox", { name: "Projeto" }).inputValue(),
    "",
  );
  assert.deepEqual(await changes(), []);
  assert.deepEqual(errors, []);
  console.log(
    "D10 · Preferência persistida, início opcional recusado sem parar a fila e aviso antigo exige nova leitura.",
  );
} finally {
  await browser.close();
}
