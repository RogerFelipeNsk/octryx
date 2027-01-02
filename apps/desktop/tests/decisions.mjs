// Em apps/desktop, executar npm run build && node tests/decisions.mjs.
// O adaptador IPC simulado registra decisões e nunca executa comandos.
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";

const browser = await chromium.launch({
  channel: process.env.PLAYWRIGHT_CHANNEL || "chrome",
});
const request = {
  approval_id: "apr-demo",
  role: "worker",
  session_id: "worker-demo",
  task_id: "task-demo",
  tool: "Bash",
  rule: "review-shell",
  targets: ["demo.md"],
  workdir: "/demo/project",
  command: "cat demo.md",
  command_truncated: false,
  summary: "ler documento",
  requested_at: "2026-09-01T00:00:00Z",
  expires_at: "2099-06-15T12:00:00Z",
  waiting_decision: false,
};
try {
  const page = await browser.newPage({
    viewport: { width: 1100, height: 720 },
  });
  page.setDefaultTimeout(5000);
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
    window.calls = [];
    window.watches = 0;
    let key = 0;
    window.__TAURI_INTERNALS__ = {
      transformCallback: () => ++key,
      invoke: (name, args) => {
        if (name === "watch") {
          window.watches++;
          window.refresh = (approvals) =>
            args.updates.onmessage({ runs: [], approvals });
          return new Promise(() => {});
        }
        if (name === "decide") {
          window.calls.push(args);
          return new Promise((resolve, reject) => {
            window.deliver = (received) =>
              received ? resolve() : reject("timeout");
          });
        }
        throw Error(name);
      },
    };
  });
  const dialog = page.getByRole("dialog");
  const button = (name) => dialog.getByRole("button", { name, exact: true });
  const push = (approvals) =>
    page.evaluate((a) => window.refresh(a), approvals);
  const calls = () => page.evaluate(() => window.calls);
  async function inspect(change = {}) {
    const item = { ...request, ...change };
    await page.goto("http://octryx.test/");
    await page.waitForFunction(() => window.watches === 1);
    await page.locator("nav button").filter({ hasText: "Fila" }).click();
    await push([item]);
    await page.locator("summary").press("Enter");
    await page.getByRole("button", { name: "Revisar decisão" }).click();
    await dialog.waitFor();
    await dialog
      .locator(".review")
      .evaluate((el) => (el.scrollTop = el.scrollHeight));
    return item;
  }
  async function deliver(success) {
    await page.evaluate((ok) => window.deliver(ok), success);
    await page.waitForFunction(() => window.watches === 2);
    await push([]);
    await page.getByText("Nenhuma intervenção pendente").waitFor();
  }

  await inspect();
  await button("Aprovar").click();
  await button("Cancelar").click();
  assert.deepEqual(await calls(), []);

  await inspect({ command_truncated: true });
  await button("Negar").waitFor();
  assert.ok(await button("Aprovar").isDisabled());
  await button("Negar").click();
  await button("Confirmar · Negar").click();
  await deliver(true);
  assert.deepEqual(
    (await calls()).map((x) => x.approve),
    [false],
  );
  await page
    .getByText(/Negativa registrada/)
    .first()
    .waitFor();
  console.log(
    "D07 · Cancelar não decide. Comando truncado só permite negativa.",
  );

  await inspect();
  await button("Aprovar").click();
  await push([]);
  await dialog.getByRole("alert").waitFor();
  assert.ok(await button("Confirmar · Aprovar").isDisabled());
  assert.deepEqual(await calls(), []);
  console.log(
    "D07 · Uma decisão na TUI desabilita a confirmação ainda aberta.",
  );

  await page.clock.install({ time: new Date("2026-10-01T10:00:00Z") });
  await inspect({ expires_at: "2026-10-01T10:00:10Z" });
  await button("Aprovar").click();
  await page.clock.fastForward(12000);
  await dialog.getByRole("alert").waitFor();
  assert.ok(await button("Confirmar · Aprovar").isDisabled());
  assert.deepEqual(await calls(), []);
  await inspect({ expires_at: "2026-09-30T10:00:00Z", waiting_decision: true });
  await dialog.getByText(/Hook expirado/).waitFor();
  await button("Aprovar").click();
  await button("Confirmar · Aprovar").dblclick();
  await deliver(true);
  const late = await calls();
  assert.equal(late.length, 1);
  assert.equal(late[0].late, true);
  assert.equal(late[0].approve, true);
  console.log(
    "D07 · Expiração exige nova revisão. Clique duplo na confirmação envia uma decisão.",
  );

  await inspect();
  await button("Aprovar").click();
  await button("Confirmar · Aprovar").click();
  await deliver(false);
  await page.getByText(/Resultado não confirmado/).waitFor();
  await page.clock.fastForward(60000);
  assert.deepEqual(await calls(), [{ request, late: false, approve: true }]);
  await page.locator("nav button").filter({ hasText: "Histórico" }).click();
  assert.equal(await page.getByText(/Aprovação registrada/).count(), 0);
  console.log(
    "D07 · Resposta perdida leva a nova leitura, sem reenvio ou registro falso.",
  );

  await inspect();
  await button("Aprovar").dblclick();
  assert.deepEqual(
    await calls(),
    [],
    "Duplo clique na escolha não deve confirmar.",
  );
  assert.deepEqual(errors, []);
  console.log("D07 · Escolha exige confirmação separada.");
} finally {
  await browser.close();
}
