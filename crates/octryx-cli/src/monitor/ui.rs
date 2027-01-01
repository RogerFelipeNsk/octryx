use super::RunStatus;
use super::paused::{self, Change, Pause};
use super::{Board, Row, Target, actions, clip, fetch, wrap};
use crate::{ControlClient, raw::RawGuard};
use anyhow::Result;
use chrono::{Local, Utc};
use crossterm::{
    event::{
        self, EnableBracketedPaste, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
        MouseButton, MouseEventKind,
    },
    execute,
};
use octryx_core::api::ApprovalRequest;
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Position, Rect},
    style::{Color, Style, Stylize},
    widgets::Paragraph,
};
use std::{
    io::{self, Write},
    path::Path,
    time::Duration,
};
use tokio::{
    signal::unix::{SignalKind, signal},
    time::{sleep, timeout},
};

const LIMIT: Duration = Duration::from_secs(5);
const AQUA: Color = Color::Rgb(84, 218, 205);
const INK: Color = Color::Rgb(18, 28, 44);
const GOLD: Color = Color::Rgb(255, 195, 98);

struct Detail {
    target: Target,
    lines: Vec<String>,
    request: Option<ApprovalRequest>,
    late: bool,
    confirm: Option<bool>,
    offset: usize,
}

impl Detail {
    fn new(row: &Row) -> Self {
        Self {
            target: row.target.clone(),
            lines: vec![row.text.clone()],
            request: None,
            late: false,
            confirm: None,
            offset: 0,
        }
    }

    fn review(&mut self, a: ApprovalRequest) {
        self.late = actions::late(&a);
        let deadline = if self.late {
            "Hook expirado. Aprovar pode liberar uma nova tentativa por até 30 min. O monitor não repete a operação."
        } else {
            "A decisão vale para este pedido. Se o hook expirar, revise novamente."
        };
        self.lines = vec![
            deadline.to_owned(),
            format!("Pedido   {}", a.approval_id),
            format!("Sessão   {} · {:?}", a.session_id, a.role),
            format!(
                "Tarefa   {}",
                a.task_id.as_ref().map_or("—", |v| v.as_str())
            ),
            format!("Pasta    {}", a.workdir),
            format!("Regra    {}", a.rule.as_deref().unwrap_or("—")),
            format!("Ação     {}", a.tool),
        ];
        for target in &a.targets {
            self.lines.push(format!("Alvo     {target}"));
        }
        self.lines.push("── Comando recebido ──".into());
        self.lines.push(a.command.chars().map(|c| {
            if c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}') {
                c.escape_unicode().to_string()
            } else {c.to_string()}
        }).collect());
        if !actions::can_approve(&a) {
            self.lines
                .push("Comando ausente ou truncado. Só é possível negar.".into());
        }
        self.request = Some(a);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Tab(usize),
    Open(usize),
    Move(bool),
    Close,
    Choose(bool),
    Confirm,
    Mark(usize),
    Plan(Change),
    Apply,
    Attach,
    Quit,
}

struct Plan {
    change: Change,
    items: Vec<Pause>,
    offset: usize,
}

#[derive(Default)]
struct Ui {
    tab: usize,
    selected: usize,
    rows: Vec<Row>,
    history: Vec<String>,
    detail: Option<Detail>,
    hits: Vec<(Rect, Action)>,
    status: String,
    notice: String,
    pending: Vec<Target>,
    loaded: bool,
    runs: usize,
    paused: usize,
    marked: Vec<Pause>,
    plan: Option<Plan>,
}

fn line(f: &mut Frame, y: u16, text: &str, style: Style) {
    f.render_widget(
        Paragraph::new(clip(text, f.area().width as usize)).style(style),
        Rect::new(0, y, f.area().width, 1),
    );
}

impl Ui {
    fn update(&mut self, b: &Board, bell: bool) -> Result<()> {
        let (queue, team) = b.lines(Utc::now());
        let added = queue
            .iter()
            .filter(|row| !self.pending.contains(&row.target))
            .count();
        if self.loaded && added > 0 {
            self.notice = format!("+{added} na fila");
            if bell {
                io::stdout().write_all(b"\x07")?;
                io::stdout().flush()?;
            }
        }
        if !self.loaded {
            self.notice.clear();
        }
        self.loaded = true;
        self.runs = b
            .runs
            .iter()
            .filter(|r| r.status == RunStatus::Active)
            .count();
        self.paused = b.paused.len();
        self.marked.retain(|p| b.paused.contains(p));
        if self
            .plan
            .as_ref()
            .is_some_and(|plan| plan.items.iter().any(|p| !b.paused.contains(p)))
        {
            self.plan = None;
            self.notice = "Seleção alterada. Confira as pausas.".into();
        }
        self.pending = queue.iter().map(|r| r.target.clone()).collect();
        let rows = match self.tab {
            0 => queue,
            1 => {
                let mut active = false;
                team.into_iter()
                    .filter(|row| {
                        if let Target::Run(_, status) = row.target {
                            active = status == RunStatus::Active;
                        }
                        active
                    })
                    .collect()
            }
            2 => b.paused.iter().map(Pause::row).collect(),
            _ => self
                .history
                .iter()
                .map(|s| Row::new(Target::History(s.clone()), s.clone()))
                .chain(
                    b.ended
                        .iter()
                        .map(|r| Row::new(r.target.clone(), r.text.clone())),
                )
                .collect(),
        };
        if let Some(d) = &self.detail {
            let invalid = !rows.iter().any(|r| r.target == d.target)
                || d.request
                    .as_ref()
                    .is_some_and(|a| actions::late(a) != d.late);
            if invalid {
                self.detail = None;
                self.notice = "Pedido ou estado mudou. Revise a fila.".into();
            }
        }
        self.selected = self
            .rows
            .get(self.selected)
            .and_then(|r| rows.iter().position(|n| n.target == r.target))
            .unwrap_or(0);
        self.rows = rows;
        Ok(())
    }

    fn buttons(&mut self, f: &mut Frame, y: u16, buttons: &[(&str, Action, Color)]) {
        let mut x = 0;
        for &(label, action, color) in buttons {
            let w = label.chars().count() as u16;
            if x + w > f.area().width {
                break;
            }
            let rect = Rect::new(x, y, w, 1);
            f.render_widget(Paragraph::new(label).fg(INK).bg(color).bold(), rect);
            self.hits.push((rect, action));
            x += w + 1;
        }
    }

    fn draw(&mut self, f: &mut Frame) {
        self.hits.clear();
        let (w, h) = (f.area().width, f.area().height);
        if w < 36 || h < 9 {
            line(f, 0, "Amplie para 36 × 9 · q sair", Style::new().fg(GOLD));
            return;
        }
        let title = if !self.loaded {
            format!(" OCTRYX   {}", self.status)
        } else {
            format!(
                " OCTRYX   {} na fila  ·  {} ativa{}  ·  {} pausada{}    {}",
                self.pending.len(),
                self.runs,
                if self.runs == 1 { "" } else { "s" },
                self.paused,
                if self.paused == 1 { "" } else { "s" },
                self.status
            )
        };
        line(f, 0, &title, Style::new().bg(INK).fg(AQUA).bold());
        let normal = Style::new().fg(Color::White);
        if let Some(plan) = &mut self.plan {
            let resume = plan.change == Change::Resume;
            let title = if resume { "RETOMAR" } else { "ENCERRAR" };
            line(
                f,
                1,
                &format!(" {title} · {} selecionada(s)", plan.items.len()),
                normal.fg(GOLD).bold(),
            );
            let warning = if resume {
                "O lead e os workers serão reiniciados com os perfis salvos."
            } else {
                "Ação definitiva. Não será possível retomar. Checkpoints e worktrees elegíveis podem ser removidos."
            };
            let mut text = vec![warning.to_owned()];
            for p in &plan.items {
                text.push(String::new());
                text.extend(p.details());
            }
            let lines = wrap(text, usize::from(w - 2));
            let height = usize::from(h - 6);
            let max = lines.len().saturating_sub(height);
            plan.offset = plan.offset.min(max);
            for (i, text) in lines.iter().skip(plan.offset).take(height).enumerate() {
                line(f, 3 + i as u16, &format!("  {text}"), normal);
            }
            let mut buttons = vec![(" Esc Cancelar ", Action::Close, Color::Gray)];
            if plan.offset == max && actions::human() {
                buttons.push((
                    if resume {
                        " S Sim, retomar "
                    } else {
                        " S Sim, encerrar "
                    },
                    Action::Apply,
                    if resume { AQUA } else { GOLD },
                ));
            } else {
                line(f, h - 1, " Role até o fim para confirmar", normal.fg(GOLD));
            }
            self.buttons(f, h - 3, &buttons);
            return;
        }
        if let Some(d) = &mut self.detail {
            let heading = match d.confirm {
                Some(true) => " CONFIRMAR APROVAÇÃO",
                Some(false) => " CONFIRMAR NEGATIVA",
                None if d.request.is_some() => " REVISAR PEDIDO",
                None => " DETALHES",
            };
            line(f, 1, heading, normal.fg(GOLD).bold());
            let height = usize::from(h - 6);
            let lines = wrap(d.lines.clone(), usize::from(w - 2));
            let max = lines.len().saturating_sub(height);
            d.offset = d.offset.min(max);
            for (i, text) in lines.iter().skip(d.offset).take(height).enumerate() {
                line(f, i as u16 + 3, &format!("  {text}"), normal);
            }
            let mut buttons = vec![(" Esc Voltar ", Action::Close, Color::Gray)];
            let mut hint = " ↑ ↓ ou roda para rolar";
            let detach;
            if !actions::human() {
                hint = " Ações reservadas ao operador humano";
            } else if let Some(approve) = d.confirm {
                let (label, color) = if approve {
                    (" S Sim, aprovar ", AQUA)
                } else {
                    (" S Sim, negar ", GOLD)
                };
                buttons.push((label, Action::Confirm, color));
                hint = " Confirme a decisão ou volte";
            } else if let Some(a) = &d.request {
                if d.offset == max {
                    if actions::can_approve(a) {
                        buttons.push((" A Aprovar ", Action::Choose(true), AQUA));
                    }
                    buttons.push((" N Negar ", Action::Choose(false), GOLD));
                } else {
                    hint = " Role até o fim para decidir";
                }
            } else if let Target::Paused(p) = &d.target {
                if p.at.is_some() {
                    buttons.push((" R Retomar ", Action::Plan(Change::Resume), AQUA));
                    buttons.push((" E Encerrar ", Action::Plan(Change::End), GOLD));
                }
            } else if matches!(d.target, Target::Session(..)) {
                buttons.push((" T Abrir terminal ", Action::Attach, AQUA));
                let prefix = char::from(crate::attach::load_prefix_byte() + 64);
                detach = format!(" Ctrl-{prefix} d retorna à central");
                hint = &detach;
            }
            let y = if d.confirm.is_some() { h - 3 } else { h - 2 };
            self.buttons(f, y, &buttons);
            line(f, h - 1, hint, normal.fg(Color::DarkGray));
            return;
        }
        let tabs = [0, 1, 2, 3].map(|n| {
            let label = if w >= 49 {
                [" 1 Fila ", " 2 Equipe ", " 3 Pausadas ", " 4 Histórico "][n]
            } else {
                ["1 Fila", "2 Equipe", "3 Pausas", "4 Hist."][n]
            };
            (
                label,
                Action::Tab(n),
                if self.tab == n { AQUA } else { Color::Gray },
            )
        });
        self.buttons(f, 1, &tabs);
        if self.rows.is_empty() && self.loaded {
            let msg = [
                "Fila livre. Pressione 2 para ver a equipe.",
                "Nenhuma run ativa.",
                "Nenhuma run pausada.",
                "Nenhuma decisão ou run encerrada.",
            ][self.tab];
            line(f, 3, msg, normal);
        }
        if self.tab == 2 {
            self.draw_paused(f);
            return;
        }
        let page = usize::from(h - 5);
        let start = self.selected.saturating_sub(page - 1);
        for (i, row) in self.rows.iter().enumerate().skip(start).take(page) {
            let y = 3 + (i - start) as u16;
            let style = if self.selected == i {
                normal.bg(INK).fg(AQUA).bold()
            } else if self.tab == 0 {
                normal.fg(GOLD)
            } else {
                normal
            };
            let marker = if self.selected == i { "› " } else { "  " };
            let text = if self.tab == 1 && matches!(row.target, Target::Run(..)) {
                row.compact()
                    .split("  lead ")
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            } else {
                row.compact()
            };
            line(f, y, &format!("{marker}{text}"), style);
            self.hits.push((Rect::new(0, y, w, 1), Action::Open(i)));
        }
        line(f, h - 2, &self.notice, normal.fg(GOLD));
        line(
            f,
            h - 1,
            " ↑↓ escolher   Enter abrir   q sair   ·   clique ou use a roda",
            normal.bg(INK),
        );
    }

    fn draw_paused(&mut self, f: &mut Frame) {
        let (w, h) = (f.area().width, f.area().height);
        let page = usize::from(h - 6);
        // Cada grupo ganha seu título, inclusive quando começa acima da janela.
        let mut start = self.selected;
        let mut used = 2;
        let path = |i: usize| match &self.rows[i].target {
            Target::Paused(p) => &p.path,
            _ => unreachable!(),
        };
        while start > 0 {
            used += 1 + usize::from(path(start) != path(start - 1));
            if used > page {
                break;
            }
            start -= 1;
        }
        let mut y = 3;
        for (i, r) in self.rows.iter().enumerate().skip(start) {
            let Target::Paused(p) = &r.target else {
                continue;
            };
            if i == start || path(i - 1) != &p.path {
                if y + 1 >= h - 3 {
                    break;
                }
                let count = self
                    .rows
                    .iter()
                    .filter(|r| matches!(&r.target,Target::Paused(other) if other.path==p.path))
                    .count();
                line(
                    f,
                    y,
                    &format!(" ◆ {}  ·  {count}", p.project()),
                    Style::new().fg(AQUA).bold(),
                );
                y += 1;
            }
            if y >= h - 3 {
                break;
            }
            let checked = self.marked.contains(p);
            let marker = if checked { "[x]" } else { "[ ]" };
            let style = if i == self.selected {
                Style::new().fg(AQUA).bg(INK).bold()
            } else if checked {
                Style::new().fg(GOLD)
            } else {
                Style::new().fg(Color::White)
            };
            line(
                f,
                y,
                &format!(
                    " {} {marker}  {}",
                    if i == self.selected { "›" } else { " " },
                    r.text
                ),
                style,
            );
            if p.at.is_some() && actions::human() {
                self.hits.push((Rect::new(3, y, 3, 1), Action::Mark(i)));
            }
            self.hits.push((Rect::new(0, y, w, 1), Action::Open(i)));
            y += 1;
        }
        line(f, h - 3, &self.notice, Style::new().fg(GOLD));
        if !self.marked.is_empty() {
            let label = format!(" E Encerrar selecionadas ({}) ", self.marked.len());
            self.buttons(f, h - 2, &[(&label, Action::Plan(Change::End), GOLD)]);
        }
        line(
            f,
            h - 1,
            " Espaço marcar   Enter detalhes   Esc limpar   q sair",
            Style::new().bg(INK),
        );
    }

    fn event(&self, e: Event) -> Option<Action> {
        let action = match e {
            Event::Mouse(m) => match m.kind {
                MouseEventKind::ScrollDown => Action::Move(true),
                MouseEventKind::ScrollUp => Action::Move(false),
                MouseEventKind::Down(MouseButton::Left) => {
                    return self
                        .hits
                        .iter()
                        .find(|(r, _)| r.contains(Position::new(m.column, m.row)))
                        .map(|(_, a)| *a);
                }
                _ => return None,
            },
            Event::Key(k) if k.kind == KeyEventKind::Press => match k.code {
                KeyCode::Char('q') => Action::Quit,
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => Action::Quit,
                KeyCode::Up | KeyCode::Char('k') => Action::Move(false),
                KeyCode::Down | KeyCode::Char('j') => Action::Move(true),
                KeyCode::Char(' ')
                    if self.tab == 2
                        && self.detail.is_none()
                        && self.plan.is_none()
                        && actions::human() =>
                {
                    Action::Mark(self.selected)
                }
                KeyCode::Enter if self.detail.is_none() && self.plan.is_none() => {
                    Action::Open(self.selected)
                }
                KeyCode::Esc => Action::Close,
                KeyCode::Char(c) if (k.modifiers - KeyModifiers::SHIFT).is_empty() => {
                    return self.hits.iter().map(|(_, a)| *a).find(|a| {
                        matches!(
                            (c.to_ascii_lowercase(), a),
                            ('1', Action::Tab(0))
                                | ('2', Action::Tab(1))
                                | ('3', Action::Tab(2))
                                | ('4', Action::Tab(3))
                                | ('e', Action::Plan(Change::End))
                                | ('r', Action::Plan(Change::Resume))
                                | ('s', Action::Apply)
                                | ('a', Action::Choose(true))
                                | ('n', Action::Choose(false))
                                | ('s', Action::Confirm)
                                | ('t', Action::Attach)
                        )
                    });
                }
                _ => return None,
            },
            _ => return None,
        };
        Some(action)
    }
}

type Screen = Terminal<CrosstermBackend<io::Stdout>>;

fn enter() -> Result<(RawGuard, Screen)> {
    let guard = RawGuard::enter();
    execute!(io::stdout(), EnableMouseCapture, EnableBracketedPaste)?;
    // Receber cliques e roda sem acumular eventos de movimento do ponteiro.
    io::stdout().write_all(b"\x1b[?1003l\x1b[?1002l\x1b[?1000h")?;
    io::stdout().flush()?;
    Ok((guard, Terminal::new(CrosstermBackend::new(io::stdout()))?))
}

async fn open(dir: &Path, row: &Row) -> Result<Detail> {
    let mut d = Detail::new(row);
    if let Target::Approval(id, sid) = &row.target {
        let mut client = ControlClient::connect(dir).await?;
        d.review(actions::lookup(&mut client, id, sid).await?);
    }
    if let Target::Paused(p) = &row.target {
        d.lines = p.details();
        let mut client = ControlClient::connect(dir).await?;
        let run: super::Run = serde_json::from_value(
            client
                .call("run.inspect", serde_json::json!({"run_id":p.id}))
                .await?,
        )?;
        anyhow::ensure!(
            run.run_id == p.id && run.status == RunStatus::Paused,
            "run alterada"
        );
        let tasks: Vec<_> = run
            .tasks
            .iter()
            .filter(|t| !t.status.is_terminal())
            .collect();
        d.lines
            .push(format!("Tarefas abertas na pausa · {}", tasks.len()));
        for t in tasks {
            d.lines
                .push(format!("{:?}  {}  rodada {}", t.status, t.id, t.round));
        }
    }
    Ok(d)
}

pub(super) async fn run(dir: &Path, bell: bool) -> Result<()> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let (mut guard, mut screen) = enter()?;
    let mut ui = Ui {
        status: "conectando".into(),
        ..Ui::default()
    };
    let mut board = None;
    let refresh = |delay| async move {
        sleep(delay).await;
        timeout(Duration::from_secs(15), fetch(dir)).await
    };
    let mut next = Box::pin(refresh(Duration::ZERO));
    let mut input = tokio::time::interval(Duration::from_millis(20));
    input.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut dirty = true;
    loop {
        if dirty {
            screen.draw(|f| ui.draw(f))?;
            dirty = false;
        }
        tokio::select! {
            _=terminate.recv()=>break,
            _=interrupt.recv()=>break,
            result=&mut next=>{
                match result {
                    Ok(Ok(b))=>{
                        ui.status=Local::now().format("%H:%M:%S").to_string();
                        ui.update(&b,bell)?;
                        board=Some(b);
                    }
                    _=>{
                        ui.status="reconectando".into();
                        ui.notice="Sem atualização · reconectando".into();
                        ui.detail=None;
                        ui.plan=None;ui.marked.clear();
                        ui.rows.clear();
                        ui.loaded=false;
                        board=None;
                    }
                }
                next.set(refresh(Duration::from_secs(3)));
                dirty=true;
                continue
            }
            _=input.tick()=>{}
        }
        if !event::poll(Duration::ZERO)? {
            continue;
        }
        let e = event::read()?;
        if matches!(e, Event::Resize(..)) {
            dirty = true;
            continue;
        }
        let Some(action) = ui.event(e) else { continue };
        dirty = true;
        match action {
            Action::Quit => break,
            Action::Close if ui.plan.is_some() => ui.plan = None,
            Action::Close if ui.detail.is_none() => ui.marked.clear(),
            Action::Close => {
                if !ui
                    .detail
                    .as_mut()
                    .is_some_and(|d| d.confirm.take().is_some())
                {
                    ui.detail = None;
                }
            }
            Action::Tab(n) => {
                if ui.tab != n {
                    ui.marked.clear();
                }
                ui.tab = n;
                ui.rows.clear();
                ui.selected = 0;
                ui.notice.clear();
                if let Some(b) = &board {
                    ui.update(b, false)?;
                }
            }
            Action::Move(down) => {
                let last = ui.rows.len().saturating_sub(1);
                let pos = if let Some(plan) = &mut ui.plan {
                    &mut plan.offset
                } else if let Some(d) = &mut ui.detail {
                    &mut d.offset
                } else {
                    &mut ui.selected
                };
                *pos = if down {
                    pos.saturating_add(1)
                } else {
                    pos.saturating_sub(1)
                };
                ui.selected = ui.selected.min(last);
            }
            Action::Mark(i) => {
                if let Some(Row {
                    target: Target::Paused(p),
                    ..
                }) = ui.rows.get(i)
                    && p.at.is_some()
                {
                    ui.selected = i;
                    if let Some(j) = ui.marked.iter().position(|m| m == p) {
                        ui.marked.remove(j);
                    } else {
                        ui.marked.push(p.clone());
                    }
                }
            }
            Action::Plan(change) => {
                let items = match &ui.detail {
                    Some(Detail {
                        target: Target::Paused(p),
                        ..
                    }) => vec![p.clone()],
                    None if change == Change::End => ui.marked.clone(),
                    _ => continue,
                };
                if !items.is_empty() {
                    ui.plan = Some(Plan {
                        change,
                        items,
                        offset: 0,
                    });
                }
            }
            Action::Apply => {
                let Some(plan) = ui.plan.take() else { continue };
                ui.detail = None;
                ui.marked.clear();
                ui.notice = execute_plan(dir, &plan, &mut screen).await?;
                ui.rows.clear();
                ui.selected = 0;
                board = None;
                next.set(refresh(Duration::ZERO));
            }
            Action::Open(i) => {
                let Some(row) = ui.rows.get(i) else { continue };
                ui.selected = i;
                match timeout(LIMIT, open(dir, row)).await {
                    Ok(Ok(detail)) => ui.detail = Some(detail),
                    _ => {
                        ui.notice = "Detalhes indisponíveis. Atualizando.".into();
                        next.set(refresh(Duration::ZERO));
                    }
                }
            }
            Action::Choose(approve) => {
                if let Some(d) = &mut ui.detail {
                    d.confirm = Some(approve);
                }
            }
            Action::Confirm => {
                let Some(d) = ui.detail.take() else { continue };
                let (Some(a), Some(approve)) = (d.request, d.confirm) else {
                    continue;
                };
                match timeout(LIMIT, actions::decide(dir, &a, d.late, approve)).await {
                    Ok(Ok(())) => {
                        let verdict = if approve { "Aprovado" } else { "Negado" };
                        ui.notice = format!("{verdict} · {}", a.approval_id);
                        ui.history.insert(
                            0,
                            format!(
                                "{}  {}  {}",
                                Local::now().format("%H:%M:%S"),
                                ui.notice,
                                a.session_id
                            ),
                        );
                        ui.history.truncate(100);
                    }
                    _ => {
                        ui.notice =
                            "Decisão não confirmada. Confira a fila antes de tentar novamente."
                                .into()
                    }
                }
                board = None;
                ui.rows.clear();
                ui.status = "atualizando".into();
                next.set(refresh(Duration::ZERO));
            }
            Action::Attach => {
                let Some(Detail {
                    target: Target::Session(run, sid),
                    ..
                }) = ui.detail.take()
                else {
                    continue;
                };
                if let Ok(Ok(id)) = timeout(LIMIT, actions::validate_attach(dir, &run, &sid)).await
                {
                    // O attach é o único leitor do teclado enquanto a central está suspensa.
                    guard.restore();
                    let result = tokio::process::Command::new(std::env::current_exe()?)
                        .arg("--data-dir")
                        .arg(dir)
                        .args(["attach", "--", id.as_str()])
                        .status()
                        .await;
                    (guard, screen) = enter()?;
                    ui.notice = if result.is_ok_and(|s| s.success()) {
                        "De volta à central"
                    } else {
                        "Terminal encerrado ou indisponível"
                    }
                    .into();
                } else {
                    ui.notice = "Sessão indisponível".into();
                }
                board = None;
                ui.rows.clear();
                ui.status = "atualizando".into();
                next.set(refresh(Duration::ZERO));
            }
        }
    }
    Ok(())
}

async fn execute_plan(dir: &Path, plan: &Plan, screen: &mut Screen) -> Result<String> {
    let total = plan.items.len();
    for (i, p) in plan.items.iter().enumerate() {
        let verb = if plan.change == Change::Resume {
            "Retomando"
        } else {
            "Encerrando"
        };
        screen.draw(|f| {
            line(
                f,
                1,
                &format!(
                    " {verb} {}/{} · {} · {}",
                    i + 1,
                    total,
                    p.project(),
                    paused::short(&p.id)
                ),
                Style::new().fg(AQUA),
            )
        })?;
        match timeout(Duration::from_secs(120), paused::apply(dir, p, plan.change)).await {
            Ok(Ok(n)) if plan.change == Change::Resume => {
                return Ok(if n == 0 {
                    "Retomada. Veja a aba Equipe.".into()
                } else {
                    format!("Retomada com {n} divergências. Confira os worktrees.")
                });
            }
            Ok(Ok(_)) => {}
            Ok(Err(err)) if err.to_string().contains("expected_paused_at") => {
                return Ok(
                    "Daemon antigo. Reinicie-o quando estiver ocioso para encerrar pela central."
                        .into(),
                );
            }
            _ => {
                return Ok(format!(
                    "{i}/{total} concluídas · {} sem confirmação. Lote interrompido.",
                    paused::short(&p.id)
                ));
            }
        }
    }
    Ok(format!("{total} encerrada(s). Veja o Histórico."))
}
