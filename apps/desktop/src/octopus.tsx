import { useLayoutEffect, useRef, useState, type KeyboardEvent } from "react";
import type { Stage, State, Zone } from "./flow";

export type Arm = {
  id: string;
  name: string;
  text: string;
  since: string;
  state: State;
  // Parou porque depende de você, e não porque falhou.
  asks?: boolean;
  stages: State[];
  live: boolean;
};
type Point = [number, number];
type Slot = { side: number; x: number; y: number; points: Point[] };

const art = new URL("../../../assets/capa.png", import.meta.url).href;
// Contorno da cabeça na arte oficial, em um recorte de 450 por 450.
const skull =
  "M200 34L250 30L300 48L318 66L350 82L385 128L419 188L418 212L410 245L390 290L385 320L352 354L318 343L300 350L262 353L200 345L150 349L138 343L90 300L78 278L82 262L50 232L32 202L31 165L40 160L37 143L65 108L100 74L150 50L196 42Z";
const icon: Record<State, string> = {
  done: "M-9 1l6 6 12-13",
  warn: "M-8-8l16 16M8-8l-16 16",
  now: "M-5-9l14 9-14 9z",
  todo: "",
};
const ASK = "M0-10v11M0 9v.1";
const N = 110;
const CURL = 34;
const OPEN_HEIGHT = 246;
const mix = (a: number, b: number, k: number) => a + (b - a) * k;
const draw = (p: Point[]) =>
  p.map(([x, y]) => x.toFixed(1) + " " + y.toFixed(1)).join("L");

// Pontos igualmente espaçados, para as ventosas não se amontoarem nas curvas.
function curve(p0: Point, p1: Point, p2: Point, p3: Point) {
  const raw = Array.from({ length: 121 }, (_, i): Point => {
    const t = i / 120;
    const u = 1 - t;
    const at = (k: 0 | 1) =>
      u ** 3 * p0[k] +
      3 * u * u * t * p1[k] +
      3 * u * t * t * p2[k] +
      t ** 3 * p3[k];
    return [at(0), at(1)];
  });
  const run = [0];
  for (let i = 1; i < raw.length; i++)
    run.push(
      run[i - 1] +
        Math.hypot(raw[i][0] - raw[i - 1][0], raw[i][1] - raw[i - 1][1]),
    );
  let j = 0;
  return Array.from({ length: N + 1 }, (_, i): Point => {
    const d = (run[120] * i) / N;
    while (j < 119 && run[j + 1] < d) j++;
    const f = (d - run[j]) / (run[j + 1] - run[j] || 1);
    return [
      mix(raw[j][0], raw[j + 1][0], f),
      mix(raw[j][1], raw[j + 1][1], f),
    ];
  });
}
function curl(p: Point[], side: number, r: number, shrink: number, turn: number) {
  const [x, y] = p[p.length - 1];
  for (let i = 1; i <= CURL; i++) {
    const k = i / CURL;
    const g = Math.PI / 2 - k * turn;
    const d = r * (1 - k * shrink);
    p.push([x + side * Math.cos(g) * d, y - r + Math.sin(g) * d]);
  }
  return p;
}
function body(p: Point[], root: number, tip: number): [Point[], Point[]] {
  const up: Point[] = [];
  const down: Point[] = [];
  const last = p.length - 1;
  p.forEach(([x, y], i) => {
    const [ax, ay] = p[Math.max(0, i - 1)];
    const [bx, by] = p[Math.min(last, i + 1)];
    const d = Math.hypot(bx - ax, by - ay) || 1;
    const w =
      i <= N ? mix(root, tip, i / N) : tip * (1 - ((i - N) / CURL) * 0.72);
    up.push([x + ((by - ay) / d) * w, y - ((bx - ax) / d) * w]);
    down.push([x - ((by - ay) / d) * w, y + ((bx - ax) / d) * w]);
  });
  return [up, down];
}

function layout(W: number, n: number, stageCount: number) {
  const small = W < 940;
  // Em janela estreita a cabeça vai para a esquerda e segura tudo à direita.
  const tiny = W < 800;
  const left = tiny ? 0 : Math.ceil(n / 2);
  const rows = tiny ? n : left;
  const H = Math.max(tiny ? 330 : 400, rows * (tiny ? 78 : 116) + 52);
  const cx = tiny ? 112 : W / 2;
  const reach = tiny ? 176 : W / 2 - 20 - (small ? 212 : 240);
  const card = W - 20 - cx - reach;
  const cy = H / 2 - 38;
  const slots = Array.from({ length: n }, (_, i): Slot => {
    const side = i < left ? -1 : 1;
    const many = side < 0 ? left : n - left;
    const row = side < 0 ? i : i - left;
    const y = H / 2 + 8 + ((row - (many - 1) / 2) * (H - 52)) / rows;
    const x = cx + side * reach;
    // Braços de cima saem dos lados da cabeça, e os de baixo saem do centro.
    const k = Math.min(1, Math.max(0, (y / H - 0.12) / 0.76));
    const width = Math.min(1, reach / 285);
    const points = curve(
      [cx + side * mix(64, 26, k), cy + mix(46, 72, k)],
      [
        cx + side * mix(185, 70, k) * width,
        cy + mix(tiny ? 40 : 116, 168, k),
      ],
      [x - side * 120 * width, y + 18 + mix(34, 4, k)],
      [x, y + 18],
    );
    return { side, x, y, points: curl(points, side, 18, 0.12, 5.9) };
  });
  const first = tiny ? 152 : small ? 176 : 218;
  const step =
    (W - first - (tiny ? 62 : small ? 74 : 100)) / (stageCount - 1);
  const start = tiny ? 70 : small ? 84 : 112;
  const end = W - (tiny ? 36 : small ? 44 : 52);
  const open = curl(
    Array.from({ length: N + 1 }, (_, i): Point => {
      const t = i / N;
      return [mix(start, end, t), 98 + Math.sin(t * 5.4 + 0.5) * 9 * (1 - t * 0.4)];
    }),
    1,
    27,
    0.5,
    6.1,
  );
  const scale = tiny ? [0.4, 0.25] : small ? [0.42, 0.3] : [0.5, 0.4];
  const nook = tiny ? 62 : small ? 74 : 92;
  return {
    W, H, cx, cy, card, slots, first, step, start, end, open, small, tiny,
    scale, nook,
  };
}

const press = (act: () => void) => ({
  onClick: act,
  onKeyDown: (e: KeyboardEvent) => {
    if (e.key !== "Enter" && e.key !== " ") return;
    e.preventDefault();
    act();
  },
});

/** O orquestrador segura uma tarefa em cada braço. Abrir um braço mostra as etapas. */
export function Octopus({
  arms,
  title,
  busy,
  open,
  stages,
  zone,
  openArm,
  openStage,
}: {
  arms: Arm[];
  title: string;
  busy: boolean;
  open?: string;
  stages: Stage[];
  zone?: Zone;
  openArm: (id: string) => void;
  openStage: (zone: Zone) => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  const svg = useRef<SVGSVGElement>(null);
  const [space, measure] = useState(0);
  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    const read = () => measure(el.clientWidth);
    read();
    const watcher = new ResizeObserver(read);
    watcher.observe(el);
    return () => watcher.disconnect();
  }, []);
  const size = layout(
    Math.max(space, 580),
    arms.length,
    Math.max(2, stages.length || 6),
  );
  const { W, H, cx, cy, card, slots } = size;
  const motion = useRef({ zoom: 0, from: 0, goal: -1, born: 0, held: "" });
  const frame = useRef(0);

  // Abrir é levar o mesmo braço da posição presa ao cartão até a posição esticada.
  // O React cuida da estrutura, e este desenho cuida da forma em cada quadro.
  useLayoutEffect(() => {
    const root = svg.current;
    if (!root || !space) return;
    const still = matchMedia("(prefers-reduced-motion: reduce)").matches;
    const m = motion.current;
    const goal = open ? 1 : 0;
    if (open) m.held = open;
    if (goal !== m.goal) {
      // O foco acompanha o nível: etapa atual ao abrir, braço ao fechar.
      if (m.goal >= 0) {
        const steps = Array.from(
          root.querySelectorAll<SVGElement>(".stage[role]"),
        );
        const stage =
          steps.find((el) => el.dataset.state !== "done") ?? steps.at(-1);
        const arm = Array.from(
          root.querySelectorAll<SVGElement>(".arm"),
        ).find((el) => el.dataset.task === m.held);
        (goal ? stage : arm)?.focus({ preventScroll: true });
      }
      m.from = m.goal < 0 ? goal : m.zoom;
      m.born = m.goal < 0 ? -Infinity : performance.now();
      m.goal = goal;
    }
    const one = (q: string) => root.querySelector<SVGGElement>(q)!;
    const all = (el: Element, q: string) =>
      Array.from(el.querySelectorAll<SVGElement>(q));
    const head = one(".head");
    const rest = all(root, ".spare, .who");
    const labels = root.querySelector<SVGGElement>(".stages");
    const parts = all(root, ".arm").map((el, i) => ({
      el,
      arm: arms[i],
      slot: slots[i],
      flesh: all(el, ".flesh")[0],
      under: all(el, ".under")[0],
      rims: all(el, ".rim"),
      cups: all(el, ".cup"),
      cards: all(el, ".card"),
    }));
    const paint = (time: number) => {
      const k = still ? 1 : Math.min(1, (time - m.born) / 560);
      const e = k < 0.5 ? 4 * k ** 3 : 1 - (-2 * k + 2) ** 3 / 2;
      const z = (m.zoom = mix(m.from, m.goal, e));
      const fade = Math.max(0, 1 - z * 2.4);
      const height = mix(H, OPEN_HEIGHT, z);
      root.setAttribute("viewBox", `0 0 ${W} ${height}`);
      root.setAttribute("height", String(height));
      const scale = mix(size.scale[0], size.scale[1], z);
      const x = mix(cx, size.nook, z) - 225 * scale;
      const y = mix(cy, 92, z) - 190 * scale;
      head.setAttribute("transform", `translate(${x} ${y}) scale(${scale})`);
      for (const el of rest) el.style.opacity = String(fade);
      if (labels) labels.style.opacity = String(Math.max(0, z * 2.2 - 1.2));
      for (const p of parts) {
        const mine = p.arm.id === m.held;
        const q = mine ? z : 0;
        p.el.style.display = mine || fade ? "" : "none";
        p.el.style.opacity = String(mine ? 1 : fade);
        for (const c of p.cards) c.style.opacity = String(fade);
        if (!mine && !fade) continue;
        const points = p.slot.points.map(([px, py], i): Point => {
          const t = Math.min(1, i / N);
          const sway =
            still || !p.arm.live
              ? 0
              : Math.sin(t * Math.PI) *
                5 *
                Math.sin(time / 620 + p.slot.y - t * 3.4) *
                (1 - q * 0.55);
          return [
            mix(px, size.open[i][0], q),
            mix(py, size.open[i][1], q) + sway,
          ];
        });
        const base = mix(16, size.tiny ? 32 : size.small ? 38 : 46, q);
        const tip = mix(4.2, 12, q);
        const [up, down] = body(points, base, tip);
        const [outer, inner] = p.slot.side < 0 ? [down, up] : [up, down];
        p.flesh.setAttribute(
          "d",
          `M${draw(up)}L${draw([...down].reverse())}Z`,
        );
        for (const r of p.rims) r.setAttribute("d", "M" + draw(outer));
        p.under.setAttribute("d", "M" + draw(inner));
        const many = Math.max(1, p.cups.length - 1);
        p.cups.forEach((cup, i) => {
          const spot = size.first + size.step * i;
          const end = (spot - size.start) / (size.end - size.start);
          const u = mix(0.3 + (0.6 * i) / many, end, q) * N;
          const j = Math.min(N - 1, Math.floor(u));
          const f = u - j;
          const dx = points[j + 1][0] - points[j][0];
          const dy = points[j + 1][1] - points[j][1];
          const d = Math.hypot(dx, dy) || 1;
          // No mapa as ventosas ficam na parte de dentro do braço.
          const off = mix(base, tip, u / N) * mix(0.3, 0, q) * p.slot.side;
          const beat =
            p.arm.stages[i] === "now" && p.arm.live && !still
              ? 1 + Math.sin(time / 330) * 0.07
              : 1;
          const size1 = mix(0.25, mix(1.12, 0.84, i / many), q) * beat;
          const sx = mix(points[j][0], points[j + 1][0], f) - (dy / d) * off;
          const sy = mix(points[j][1], points[j + 1][1], f) + (dx / d) * off;
          cup.setAttribute(
            "transform",
            `translate(${sx.toFixed(1)} ${sy.toFixed(1)}) scale(${size1.toFixed(3)})`,
          );
          (cup.lastElementChild as SVGElement).style.opacity = String(q);
        });
      }
      return k === 1;
    };
    const live = !still && arms.some((a) => a.live);
    let last = 0;
    const loop = (time: number) => {
      // Terminada a abertura, 20 quadros por segundo bastam para o balanço.
      const opening = time - m.born < 620;
      if (opening || time - last > 48) {
        last = time;
        paint(time);
      }
      // Sem trabalho em curso ou com a janela em segundo plano, o desenho para.
      const more = opening || (live && document.hasFocus());
      frame.current = more ? requestAnimationFrame(loop) : 0;
    };
    const wake = () => {
      if (!frame.current) frame.current = requestAnimationFrame(loop);
    };
    paint(performance.now());
    frame.current = requestAnimationFrame(loop);
    window.addEventListener("focus", wake);
    return () => {
      window.removeEventListener("focus", wake);
      cancelAnimationFrame(frame.current);
    };
  });

  const spare = (
    [
      [-38, 160, -1],
      [38, 160, 1],
      [-104, 140, -1],
      [104, 140, 1],
      [-146, 88, -1],
      [146, 88, 1],
      [0, 170, 1],
      [-70, 158, -1],
    ] as const
  )
    .slice(0, Math.max(0, 8 - arms.length))
    .filter(([x]) => !size.tiny || Math.abs(x) < 100);
  const cut = (s: string, width: number, letter: number) => {
    const fit = Math.floor(width / letter);
    return s.length > fit ? s.slice(0, fit - 1).trimEnd() + "…" : s;
  };
  return (
    <div className="sea" ref={box} data-open={!!open}>
      <svg ref={svg} width={W} role="group" aria-label="Tarefas do orquestrador">
        <defs>
          <radialGradient
            id="water"
            gradientUnits="userSpaceOnUse"
            cx={cx}
            cy={-60}
            r={W * 0.72}
          >
            <stop offset="0" stopColor="#10455f" />
            <stop offset=".55" stopColor="#08203a" />
            <stop offset="1" stopColor="#040c1b" />
          </radialGradient>
          <linearGradient id="steel" x1="0" x2="0" y1="0" y2="1">
            <stop offset="0" stopColor="#5d6fa3" />
            <stop offset=".5" stopColor="#333f6b" />
            <stop offset="1" stopColor="#151c39" />
          </linearGradient>
          <radialGradient id="cup">
            <stop offset=".3" stopColor="#071022" />
            <stop offset="1" stopColor="#1b2850" />
          </radialGradient>
          <clipPath id="skull">
            <path d={skull} />
          </clipPath>
        </defs>
        <rect width={W} height={Math.max(H, OPEN_HEIGHT)} fill="url(#water)" />
        <g className="spare" aria-hidden>
          {spare.map(([x, y, side]) => {
            const points = curl(
              curve(
                [cx + x * 0.3, cy + 58],
                [cx + x * 0.5, cy + 112],
                [cx + x - side * 20, cy + y + 7],
                [cx + x, cy + y],
              ),
              side,
              13,
              0.6,
              6.2,
            );
            const [up, down] = body(points, 15, 4);
            return (
              <g key={x}>
                <path
                  d={`M${draw(up)}L${draw([...down].reverse())}Z`}
                  fill="#1a2444"
                />
                <path
                  d={"M" + draw(side < 0 ? down : up)}
                  fill="none"
                  stroke="#3b4a78"
                  strokeWidth="1.5"
                />
              </g>
            );
          })}
        </g>
        {arms.map((a, i) => {
          const { side, x, y } = slots[i];
          const edge = side < 0 ? x - card : x;
          const text = edge + (side < 0 ? 15 : 31);
          const room = card - 46;
          const whole = a.text + a.since;
          return (
            <g
              key={a.id}
              className="arm"
              data-state={a.state}
              data-task={a.id}
              aria-hidden={!!open}
              {...(open
                ? {}
                : {
                    role: "button",
                    tabIndex: 0,
                    "aria-label": a.name + ": " + whole,
                    ...press(() => openArm(a.id)),
                  })}
            >
              <title>{a.name + ": " + whole}</title>
              <g className="card">
                <rect
                  className="box"
                  x={edge}
                  y={y - 30}
                  width={card}
                  height={60}
                  rx={12}
                />
                <text className="name" x={text} y={y - 4}>
                  {cut(a.name, room, 7.6)}
                </text>
                <text className="what" x={text} y={y + 15}>
                  {whole.length * 6 < room ? whole : cut(a.text, room, 6)}
                </text>
                <circle cx={x} cy={y} r={16} fill="#0a1830" />
              </g>
              <path className="flesh" fill="url(#steel)" />
              <path className="under" />
              <path className="rim glow" />
              <path className="rim" />
              <g className="card">
                <circle cx={x} cy={y} r={10} fill="currentColor" />
                <path
                  className="mark"
                  d={a.asks ? ASK : icon[a.state]}
                  data-solid={a.state === "now"}
                  transform={`translate(${x} ${y}) scale(.55)`}
                />
              </g>
              {a.stages.map((state, k) => (
                <g className="cup" key={k} data-state={state}>
                  {state !== "todo" && (
                    <circle r={31} fill="currentColor" opacity=".2" />
                  )}
                  <circle
                    r={22}
                    fill="url(#cup)"
                    stroke="currentColor"
                    strokeWidth={state === "todo" ? 5 : 7}
                  />
                  <path
                    d={icon[state]}
                    fill={state === "now" ? "currentColor" : "none"}
                    stroke="currentColor"
                    strokeWidth="4.5"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  />
                </g>
              ))}
            </g>
          );
        })}
        <g className="head" aria-hidden>
          <path
            d={skull}
            fill="#050b1a"
            stroke="#050b1a"
            strokeWidth="16"
            strokeLinejoin="round"
          />
          <image
            href={art}
            x={-288}
            y={-90}
            width={1774}
            height={887}
            clipPath="url(#skull)"
          />
          {!busy && <path d={skull} fill="#050b1a" opacity=".5" />}
        </g>
        <text className="who name" x={cx} y={26} textAnchor="middle">
          {title}
        </text>
        {open && (
          <g className="stages">
            {stages.map((s, i) => {
              const x = size.first + size.step * i;
              return (
                <g
                  key={s.zone}
                  className="stage"
                  data-state={s.state}
                  data-zone={s.zone}
                  {...(s.open
                    ? {
                        role: "button",
                        tabIndex: 0,
                        "aria-pressed": zone === s.zone,
                        "aria-label": `${s.name}: ${s.text}`,
                        ...press(() => openStage(s.zone)),
                      }
                    : {})}
                >
                  <rect
                    x={x - size.step / 2 + 3}
                    y={42}
                    width={size.step - 6}
                    height={OPEN_HEIGHT - 42}
                    rx={14}
                  />
                  <text className="name" x={x} y={180} textAnchor="middle">
                    {s.name}
                  </text>
                  <text className="what" x={x} y={200} textAnchor="middle">
                    {cut(s.text, size.step - 6, 6)}
                  </text>
                  <text className="time" x={x} y={218} textAnchor="middle">
                    {s.time}
                  </text>
                  {zone === s.zone && (
                    <path
                      className="notch"
                      d={`M${x - 11} ${OPEN_HEIGHT}l11-12 11 12z`}
                    />
                  )}
                </g>
              );
            })}
          </g>
        )}
      </svg>
    </div>
  );
}
