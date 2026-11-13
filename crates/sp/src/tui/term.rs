//! Полноэкранный режим: альтернативный экран терминала, как у vim или htop.
//! При выходе терминал возвращается в прежний вид.

use std::io::{Stdout, Write, stdout};

use anyhow::Result;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use ratatui::crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::crossterm::{cursor, execute, terminal};
use ratatui::layout::Rect;
use ratatui::{Frame, Terminal};

pub struct Tui {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

fn enter() -> Result<()> {
    terminal::enable_raw_mode()?;
    execute!(stdout(), EnterAlternateScreen, EnableBracketedPaste)?;
    Ok(())
}

fn leave() -> Result<()> {
    execute!(
        stdout(),
        DisableBracketedPaste,
        LeaveAlternateScreen,
        cursor::Show
    )?;
    terminal::disable_raw_mode()?;
    stdout().flush()?;
    Ok(())
}

impl Tui {
    pub fn new() -> Result<Self> {
        enter()?;
        // альтернативный экран уже пуст, а первый кадр рисуется целиком
        let terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
        Ok(Self { terminal })
    }

    pub fn draw(&mut self, f: impl FnOnce(&mut Frame)) -> Result<()> {
        self.terminal.draw(f)?;
        Ok(())
    }

    pub fn restore(&mut self) -> Result<()> {
        leave()
    }

    /// Временно отдаёт терминал (например, для `sp login`).
    pub fn suspend(&mut self) -> Result<()> {
        leave()
    }

    pub fn resume(&mut self) -> Result<()> {
        enter()?;
        // полная перерисовка без clear(): тот спрашивает у терминала позицию курсора
        let size = self.terminal.size()?;
        self.terminal
            .resize(Rect::new(0, 0, size.width, size.height))?;
        Ok(())
    }
}
