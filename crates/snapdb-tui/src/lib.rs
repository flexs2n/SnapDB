use std::io::{self, IsTerminal};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use snapdb_core::{BranchSummary, CoreError, LogEntry, SnapDb, StatusReport};
use snapdb_diff::{DiffOptions, GuardrailPolicy, format_terminal};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActivePane {
    Branches,
    Snapshots,
    Diff,
}

struct AppState {
    status: StatusReport,
    branches: Vec<BranchSummary>,
    snapshots: Vec<LogEntry>,
    diff_text: String,
    diff_scroll: u16,
    active_pane: ActivePane,
    branch_state: ListState,
    snapshot_state: ListState,
    confirm_rewind: Option<String>,
    banner: Option<String>,
}

impl AppState {
    fn new(
        status: StatusReport,
        branches: Vec<BranchSummary>,
        snapshots: Vec<LogEntry>,
        diff_text: String,
    ) -> Self {
        let mut branch_state = ListState::default();
        if !branches.is_empty() {
            branch_state.select(Some(0));
        }
        let mut snapshot_state = ListState::default();
        if !snapshots.is_empty() {
            snapshot_state.select(Some(0));
        }
        Self {
            status,
            branches,
            snapshots,
            diff_text,
            diff_scroll: 0,
            active_pane: ActivePane::Branches,
            branch_state,
            snapshot_state,
            confirm_rewind: None,
            banner: None,
        }
    }

    fn move_down(&mut self) {
        match self.active_pane {
            ActivePane::Branches => step_list(&mut self.branch_state, self.branches.len(), 1),
            ActivePane::Snapshots => step_list(&mut self.snapshot_state, self.snapshots.len(), 1),
            ActivePane::Diff => {
                let max_scroll = self.diff_text.lines().count().saturating_sub(1) as u16;
                self.diff_scroll = self.diff_scroll.saturating_add(1).min(max_scroll);
            }
        }
    }

    fn move_up(&mut self) {
        match self.active_pane {
            ActivePane::Branches => step_list(&mut self.branch_state, self.branches.len(), -1),
            ActivePane::Snapshots => step_list(&mut self.snapshot_state, self.snapshots.len(), -1),
            ActivePane::Diff => {
                self.diff_scroll = self.diff_scroll.saturating_sub(1);
            }
        }
    }

    fn toggle_pane(&mut self) {
        self.active_pane = match self.active_pane {
            ActivePane::Branches => ActivePane::Snapshots,
            ActivePane::Snapshots => ActivePane::Diff,
            ActivePane::Diff => ActivePane::Branches,
        };
    }

    fn selected_branch(&self) -> Option<&BranchSummary> {
        self.branch_state
            .selected()
            .and_then(|i| self.branches.get(i))
    }

    fn selected_snapshot(&self) -> Option<&LogEntry> {
        self.snapshot_state
            .selected()
            .and_then(|i| self.snapshots.get(i))
    }
}

struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

pub async fn run_tui(snapdb: &SnapDb) -> Result<(), CoreError> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(CoreError::Usage(
            "snapdb ui requires an interactive terminal (TTY)".to_string(),
        ));
    }

    let mut app = load_state(snapdb).await?;

    install_panic_hook();
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let _guard = TerminalGuard;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    loop {
        terminal.draw(|frame| render(frame, &mut app))?;

        if event::poll(Duration::from_millis(200))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            if let Some(target_snap) = app.confirm_rewind.clone() {
                app.confirm_rewind = None;
                if key.code == KeyCode::Char('y') {
                    match snapdb.rewind(Some(&target_snap), false).await {
                        Ok(op_id) => {
                            app = load_state(snapdb).await?;
                            app.banner = Some(format!("Rewound to {target_snap} ({op_id})"));
                        }
                        Err(err) => {
                            app.banner = Some(format!("Rewind failed: {err}"));
                        }
                    }
                } else {
                    app.banner = Some("Rewind cancelled".to_string());
                }
                continue;
            }

            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => break,
                KeyCode::Down | KeyCode::Char('j') => app.move_down(),
                KeyCode::Up | KeyCode::Char('k') => app.move_up(),
                KeyCode::Tab => app.toggle_pane(),
                KeyCode::Enter if app.active_pane == ActivePane::Branches => {
                    if let Some(br) = app.selected_branch().cloned() {
                        match snapdb.switch(&br.name) {
                            Ok(_) => {
                                app = load_state(snapdb).await?;
                                app.banner = Some(format!("Switched to branch '{}'", br.name));
                            }
                            Err(err) => {
                                app.banner = Some(format!("Switch failed: {err}"));
                            }
                        }
                    }
                }
                KeyCode::Char('r') if app.active_pane == ActivePane::Snapshots => {
                    if let Some(snap) = app.selected_snapshot() {
                        let target = snap
                            .label
                            .clone()
                            .unwrap_or_else(|| snap.snapshot_id.clone());
                        app.confirm_rewind = Some(target);
                    }
                }
                _ => {}
            }
        }
    }

    Ok(())
}

async fn load_state(snapdb: &SnapDb) -> Result<AppState, CoreError> {
    let status = snapdb.status(false).await?;
    let branches = snapdb.list().await?;
    let snapshots = snapdb.log(50)?;
    let diff_text = match snapdb
        .diff(
            None,
            None,
            &DiffOptions::default(),
            &GuardrailPolicy::default(),
        )
        .await
    {
        Ok(report) => format_terminal(&report),
        Err(err) => format!("Diff unavailable: {err}"),
    };
    Ok(AppState::new(status, branches, snapshots, diff_text))
}

fn render(frame: &mut Frame<'_>, app: &mut AppState) {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Percentage(55),
            Constraint::Min(6),
            Constraint::Length(2),
        ])
        .split(frame.area());

    let total_branch_bytes: u64 = app.branches.iter().map(|b| b.size_bytes).sum();
    let header_text = format!(
        " SnapDB | worktree: {} | git: {} | db: {} | engine: {} | cow: {} | disk: {} ",
        app.status.worktree_id,
        app.status.git_branch.as_deref().unwrap_or("detached"),
        app.status.db_branch,
        app.status.engine,
        app.status.cow_method,
        format_bytes(total_branch_bytes)
    );
    let header = Paragraph::new(header_text).block(
        Block::default()
            .borders(Borders::ALL)
            .title("Active Context"),
    );
    frame.render_widget(header, vertical[0]);

    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
        .split(vertical[1]);

    let branch_items: Vec<ListItem<'_>> = app
        .branches
        .iter()
        .map(|b| {
            let marker = if b.name == app.status.db_branch {
                "*"
            } else {
                " "
            };
            ListItem::new(format!(
                "{marker} {} [{}] ({}) {}",
                b.name,
                b.engine,
                b.cow_method,
                format_bytes(b.size_bytes)
            ))
        })
        .collect();
    let branch_border = pane_border_style(app.active_pane == ActivePane::Branches);
    let branch_list = List::new(branch_items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(branch_border)
                .title("Branches (Enter: switch)"),
        )
        .highlight_style(
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );
    frame.render_stateful_widget(branch_list, panes[0], &mut app.branch_state);

    let snap_items: Vec<ListItem<'_>> = app
        .snapshots
        .iter()
        .map(|s| {
            ListItem::new(format!(
                "{} [{}] {} ({})",
                s.label.as_deref().unwrap_or(&s.snapshot_id),
                s.kind,
                s.summary.as_deref().unwrap_or("-"),
                format_bytes(s.size_bytes)
            ))
        })
        .collect();
    let snap_border = pane_border_style(app.active_pane == ActivePane::Snapshots);
    let snap_list = List::new(snap_items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(snap_border)
                .title("Snapshots (r: rewind)"),
        )
        .highlight_style(
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );
    frame.render_stateful_widget(snap_list, panes[1], &mut app.snapshot_state);

    let diff_border = pane_border_style(app.active_pane == ActivePane::Diff);
    let diff_widget = Paragraph::new(app.diff_text.as_str())
        .wrap(Wrap { trim: false })
        .scroll((app.diff_scroll, 0))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(diff_border)
                .title("Active Branch Diff"),
        );
    frame.render_widget(diff_widget, vertical[2]);

    let footer_text = if let Some(target) = &app.confirm_rewind {
        format!(" CONFIRM REWIND to '{target}'? Press 'y' to proceed, any other key to cancel ")
    } else if let Some(msg) = &app.banner {
        format!(" {msg} | Tab: pane | j/k: move | Enter: switch | r: rewind | q: quit ")
    } else {
        " Tab: switch pane | j/k: move | Enter: switch branch | r: rewind snapshot | q: quit "
            .to_string()
    };
    let footer = Paragraph::new(footer_text);
    frame.render_widget(footer, vertical[3]);
}

pub fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

fn pane_border_style(active: bool) -> Style {
    if active {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    }
}

fn step_list(state: &mut ListState, len: usize, delta: isize) {
    if len == 0 {
        state.select(None);
        return;
    }
    let current = state.selected().unwrap_or(0) as isize;
    let next = (current + delta).rem_euclid(len as isize) as usize;
    state.select(Some(next));
}

fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        prev(info);
    }));
}

fn restore_terminal() {
    let _ = disable_raw_mode();
    let mut stdout = io::stdout();
    let _ = execute!(stdout, LeaveAlternateScreen);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_list_wraps_cleanly_in_both_directions() {
        let mut state = ListState::default();
        state.select(Some(0));
        step_list(&mut state, 3, -1);
        assert_eq!(state.selected(), Some(2));
        step_list(&mut state, 3, 1);
        assert_eq!(state.selected(), Some(0));
    }

    #[test]
    fn formats_disk_sizes_readably() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MiB");
    }
}
