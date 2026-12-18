use std::io::{self, IsTerminal};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};
use ratatui::{Frame, Terminal};
use snapdb_core::{BranchSummary, CoreError, LogEntry, SnapDb, StatusReport};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActivePane {
    Branches,
    Snapshots,
}

struct AppState {
    status: StatusReport,
    branches: Vec<BranchSummary>,
    snapshots: Vec<LogEntry>,
    active_pane: ActivePane,
    branch_state: ListState,
    snapshot_state: ListState,
}

impl AppState {
    fn new(status: StatusReport, branches: Vec<BranchSummary>, snapshots: Vec<LogEntry>) -> Self {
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
            active_pane: ActivePane::Branches,
            branch_state,
            snapshot_state,
        }
    }

    fn move_down(&mut self) {
        match self.active_pane {
            ActivePane::Branches => step_list(&mut self.branch_state, self.branches.len(), 1),
            ActivePane::Snapshots => step_list(&mut self.snapshot_state, self.snapshots.len(), 1),
        }
    }

    fn move_up(&mut self) {
        match self.active_pane {
            ActivePane::Branches => step_list(&mut self.branch_state, self.branches.len(), -1),
            ActivePane::Snapshots => step_list(&mut self.snapshot_state, self.snapshots.len(), -1),
        }
    }

    fn toggle_pane(&mut self) {
        self.active_pane = match self.active_pane {
            ActivePane::Branches => ActivePane::Snapshots,
            ActivePane::Snapshots => ActivePane::Branches,
        };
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

    let status = snapdb.status(false).await?;
    let branches = snapdb.list()?;
    let snapshots = snapdb.log(50)?;
    let mut app = AppState::new(status, branches, snapshots);

    install_panic_hook();
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let _guard = TerminalGuard;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    loop {
        terminal.draw(|frame| render(frame, &mut app))?;

        if event::poll(Duration::from_millis(200))? {
            if let Event::Key(key) = event::read()? {
                match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => break,
                    KeyCode::Down | KeyCode::Char('j') => app.move_down(),
                    KeyCode::Up | KeyCode::Char('k') => app.move_up(),
                    KeyCode::Tab => app.toggle_pane(),
                    _ => {}
                }
            }
        }
    }

    Ok(())
}

fn render(frame: &mut Frame<'_>, app: &mut AppState) {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(2),
        ])
        .split(frame.area());

    let header_text = format!(
        " SnapDB | worktree: {} | git: {} | db: {} | engine: {} | cow: {} | stale: {} ",
        app.status.worktree_id,
        app.status.git_branch.as_deref().unwrap_or("detached"),
        app.status.db_branch,
        app.status.engine,
        app.status.cow_method,
        app.status.base_stale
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
                "{marker} {} [{}] ({})",
                b.name, b.engine, b.cow_method
            ))
        })
        .collect();
    let branch_border = pane_border_style(app.active_pane == ActivePane::Branches);
    let branch_list = List::new(branch_items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(branch_border)
                .title("Branches"),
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
                s.size_bytes
            ))
        })
        .collect();
    let snap_border = pane_border_style(app.active_pane == ActivePane::Snapshots);
    let snap_list = List::new(snap_items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(snap_border)
                .title("Snapshots"),
        )
        .highlight_style(
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );
    frame.render_stateful_widget(snap_list, panes[1], &mut app.snapshot_state);

    let footer = Paragraph::new(" Tab: switch pane | j/k or arrows: navigate | q/Esc: quit ");
    frame.render_widget(footer, vertical[2]);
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
}
