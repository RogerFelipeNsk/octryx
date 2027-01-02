// npm run build && node tests/operations.mjs. O IPC e as preferências são descartáveis.
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";

const browser = await chromium.launch({
  channel: process.env.PLAYWRIGHT_CHANNEL || "chrome",
});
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
    window.writes = 0;
    window.ops = [];
    const fields = {
      title: "Falha no total",
      objective: "Somar",
      acceptance: "",
      owner: "",
      validation: "",
      scope: "",
    };
    const v = {
      version: 1,
      connection: {
        account: "sample",
        user: "sample",
        name: "Backlog",
        map: {
          board: "1",
          group: "g",
          owner: "",
          description: "desc",
          status: "state",
          acceptance: "",
        },
        write: false,
        can_publish: true,
        missing: [],
      },
      cards: [{ id: "T-7", fields, status: "Aberta", revision: "rev" }],
      drafts: [],
      calls: 0,
      bytes: 0,
    };
    window.__TAURI_INTERNALS__ = {
      transformCallback: () => 1,
      invoke: async (name, args) => {
        if (name === "watch") {
          args.updates.onmessage({
            runs:
              location.search === "?empty"
                ? []
                : [
                    {
                      id: "run-fixture",
                      status: "ACTIVE",
                      path: "/demo/one",
                      agents: [
                        {
                          id: "lead-fixture",
                          role: "Lead",
                          profile: "Orquestrador",
                          model: "Modelo local",
                          state: { state: "busy" },
                        },
                      ],
                      tasks: [],
                      checkpoint_tasks: [],
                      unconfined: false,
                    },
                  ],
            approvals: [],
          });
          return new Promise(() => {});
        }
        if (name === "prerequisites") {
          return [
            "contexto",
            "instruções do agente",
            "validação declarada",
          ].map((item, i) => ({
            item,
            estado: i === 1 && !window.fixed ? "bloqueado" : "verificado",
            evidencia:
              i === 1 ? (window.fixed ? "AGENTS.md" : "") : "README.md",
            proximo: "Adicione AGENTS.md ao projeto",
          }));
        }
        if (name === "delivery") {
          const first = {
            id: "T-7",
            delivery_id: "fatura-7",
            run_id: args.deliveryId ? "run-primeira" : args.run,
            run_status: args.deliveryId ? "ENDED" : "ACTIVE",
            goal: "Somar a fatura",
            status: "APPROVED",
            ready: true,
            planned: true,
            round: 2,
            rounds_total: 2,
            limits: { max_rounds: 3, max_total_minutes: 120 },
            base: "abc987",
            commit: "cafe123",
            checks: 2,
            reviewer: "auditor",
            history: [{ kind: "approved", at: "2026-12-01T10:00:00Z" }],
            issues: [],
            criteria: ["2+2=4"],
            resources: ["db:total"],
            paths: ["src/**"],
            depends_on: [],
          };
          return {
            run: args.run,
            delivery_id: args.deliveryId,
            status: "ACTIVE",
            usage: {
              with_tokens: 1,
              with_credits: 1,
              sessions: 2,
              uncached_tokens: 50,
              credits_milli: 125,
              token_budget: 100,
            },
            nodes: [
              first,
              {
                ...first,
                id: "T-8",
                goal: "Exportar resumo",
                depends_on: ["T-7"],
                ready: false,
                status: "CREATED",
                rounds_total: 0,
                base: null,
                commit: null,
                reviewer: null,
                wait: "Reserva de T-9 · db:total",
                history: [],
              },
            ],
          };
        }
        if (name === "evidence")
          return {
            commit: "cafe123",
            subject: "Somar a fatura",
            files: [],
            hidden_files: 0,
            rounds: [
              {
                round: 2,
                passed: true,
                tests: [
                  {
                    command: "cargo test",
                    ok: true,
                    code: 0,
                    ms: 900,
                    timed_out: false,
                    output: "saída de " + args.run,
                  },
                ],
                outside: [],
                sensitive: [],
                review: {
                  by: "auditor",
                  approved: true,
                  summary: "Soma conferida",
                  items: [],
                },
              },
            ],
          };
        if (name === "board_handoff") {
          const input = args.input;
          if (
            input.run !== "run-fixture" ||
            input.paths[0] !== "src/**" ||
            input.checks[0] !== "cargo test" ||
            input.delivery_id !== "fatura-7" ||
            input.id !== "T-7"
          )
            throw Error("contrato divergente");
          if (input.confirmation === "proof") return { task_id: "board-test" };
          return {
            confirmation: "proof",
            task: { id: "board-test", allowed_paths: input.paths },
          };
        }
        if (name === "board_projects") return [["/demo/one", "fixture"]];
        if (name !== "board_action") throw Error(name);
        const { operation: o, provider } = args.request;
        if (provider !== "fixture") throw Error("provedor incorreto");
        window.ops.push(o.action);
        v.selected = null;
        v.preview = null;
        if (o.action === "import") {
          v.drafts = [
            {
              id: o.id,
              origin: o.id,
              fields,
              stage: "bloqueada",
              questions: ["Qual critério comprova o aceite?"],
            },
          ];
          v.selected = o.id;
        }
        if (o.action === "save") {
          v.drafts[0].fields = o.fields;
          v.selected = o.id;
          if (o.fields.acceptance && o.fields.scope && o.fields.validation) {
            v.drafts[0].stage = "pronta";
            v.drafts[0].questions = [];
          }
        }
        if (o.action === "start") v.drafts[0].stage = "iniciada";
        if (o.action === "enable") v.connection.write = o.write;
        if (o.action === "preview")
          v.preview = {
            id: o.id,
            from: "Aberta",
            to: o.status,
            confirmation: "sim",
          };
        if (o.action === "publish") {
          if (o.confirmation !== "sim") throw Error("prévia ausente");
          window.writes++;
          v.last_receipt = { id: o.id, to: o.status };
        }
        return structuredClone(v);
      },
    };
  });
  const button = (name) => page.getByRole("button", { name, exact: true });
  await page.goto("http://octryx.test/");
  await button("Tarefas").click();
  await page
    .getByRole("combobox", { name: "Projeto" })
    .selectOption("/demo/one");
  await page.getByText("Falha no total · Aberta").click();
  await button("Importar").click();
  await page.getByText(/Qual critério/).waitFor();
  assert(await button("Iniciar tarefa").isDisabled());
  for (const [name, val] of [
    ["Critérios de aceite", "2+2=4"],
    ["Escopo", "src"],
    ["Como validar", "teste"],
  ]) {
    await page.getByRole("textbox", { name, exact: true }).fill(val);
  }
  await button("Salvar e validar").click();
  await button("Iniciar tarefa").click();
  await page.getByLabel(/Caminhos permitidos/).fill("src/**");
  if (await button("Revisar delegação").isEnabled()) throw Error("Falta check local");
  await page.getByLabel(/ID da entrega/).fill("fatura-7");
  await page.getByLabel(/Comandos de validação locais/).fill("cargo test");
  await button("Revisar delegação").click();
  await button("Cancelar delegação").click();
  await button("Revisar delegação").click();
  await button("Confirmar delegação").click();
  await page.getByText(/Tarefa registrada na equipe/).waitFor();
  await button("Habilitar escrita de status").click();
  await page
    .getByRole("textbox", { name: "Novo status na origem" })
    .fill("Feita");
  await button("Revisar publicação").click();
  await button("Cancelar").click();
  assert.equal(await page.evaluate(() => window.writes), 0);
  await button("Revisar publicação").click();
  await button("Confirmar publicação").click();
  await page.getByText(/Confirmado na origem/).waitFor();
  assert.equal(await page.evaluate(() => window.writes), 1);
  await button("Esteira").click();
  await page.setViewportSize({ width: 1440, height: 930 });
  await page.getByText("1 na fila e 1 pronta para integrar").waitFor();
  await page.getByText(/50 tokens sem cache/).waitFor();
  await page.getByText(/0,125 créditos/).waitFor();
  await page.getByText("1/2 sessões com tokens").waitFor();
  await page.locator("main").evaluate((el) => (el.scrollTop = 0));
  if (process.env.OCTRYX_SCREENSHOT)
    await page.screenshot({ path: process.env.OCTRYX_SCREENSHOT });
  await button("Nova tarefa").click();
  await page
    .getByRole("textbox", { name: "Título", exact: true })
    .fill("Preservar rascunho");
  await button("Repositório").click();
  await page.getByText("instruções do agente · bloqueado").waitFor();
  await page.evaluate(() => (window.fixed = true));
  await button("Validar novamente").click();
  await page.getByText("instruções do agente · verificado").waitFor();
  await button("Nova tarefa").click();
  assert.equal(
    await page
      .getByRole("textbox", { name: "Título", exact: true })
      .inputValue(),
    "Preservar rascunho",
  );
  await button("Fluxo").click();
  await page.locator("main").evaluate((el) => (el.scrollTop = 0));
  if (process.env.OCTRYX_SCREENSHOT)
    await page.screenshot({
      path: process.env.OCTRYX_SCREENSHOT.replace(".png", "-ready.png"),
    });
  const arm = (id) => page.locator(`.arm[data-task="${id}"]`);
  const stage = (zone) => page.locator(`.stage[data-zone="${zone}"]`);
  await button("Abrir entrega fatura-7").click();
  await arm("T-7").locator(".box").click();
  await page.getByText("Execução de origem: run-primeira, encerrada").waitFor();
  await button("Todas as tarefas").click();
  await button("Só esta execução").click();
  await page.getByLabel("Consultar entrega por ID").fill("fatura-7");
  await button("Ver entrega").click();
  await arm("T-7").locator(".box").click();
  // A prova vem da execução que fez a tarefa, e não da que está aberta.
  await stage("test").locator("rect").click();
  await page.getByText("saída de run-primeira").waitFor();
  await button("Todas as tarefas").click();
  await button("Só esta execução").click();
  await arm("T-7").locator(".box").click();
  await stage("test").locator("rect").click();
  await page.getByText("saída de run-fixture").waitFor();
  await stage("review").locator("rect").click();
  await page.getByText("auditor aprovou").waitFor();
  await button("Todas as tarefas").click();
  assert.equal(await page.locator(".diagram path").count(), 1);
  await page.locator(".diagram").getByText("Exportar resumo").click();
  await page.getByRole("heading", { name: "Reserva de T-9 · db:total" }).waitFor();
  assert.equal(await stage("ready").getAttribute("role"), null);
  await button("Todas as tarefas").click();
  await page.getByLabel("Buscar").fill("T-7");
  assert.equal(await page.locator(".diagram button").count(), 1);
  assert.equal(await page.locator(".arm").count(), 1);
  console.log(
    "R07–R09 · Dependência, reserva e evidência da revisão selecionada.",
  );
  await page.goto("http://octryx.test/?empty");
  await button("Esteira").click();
  await page
    .getByRole("combobox", { name: "Projeto" })
    .selectOption("/demo/one");
  await page.getByRole("heading", { name: "Criar tarefa" }).waitFor();
  await page.getByText("Falha no total · Aberta").click();
  await button("Importar").click();
  await page.getByLabel(/Critérios de aceite/).fill("2+2=4");
  await page.getByRole("textbox", { name: "Escopo", exact: true }).fill("src");
  await page.getByRole("textbox", { name: "Como validar" }).fill("teste");
  await button("Salvar e validar").click();
  await page.getByText("Início bloqueado pelo repositório").waitFor();
  assert(await button("Iniciar tarefa").isDisabled());
  await page.evaluate(() => (window.fixed = true));
  await button("Revalidar projeto").click();
  await button("Iniciar tarefa").click();
  await page.getByText(/Nenhum agente foi iniciado/).waitFor();
  console.log(
    "Esteira · Sem execução, bloqueio, revalidação e início com o rascunho preservado.",
  );
  assert.deepEqual(errors, []);
  console.log(
    "R04–R06 · Fonte externa, validação, início, cancelamento e confirmação única.",
  );
} finally {
  await browser.close();
}
