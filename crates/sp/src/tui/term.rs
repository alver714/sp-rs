//! Полноэкранный режим: альтернативный экран терминала, как у vim или htop.
//! При выходе терминал возвращается в прежний вид.

use std::io::{Stdout, Write, stdout};

use anyhow::Result;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use ratatui::crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::crossterm::{cursor, execute, terminal};
use ratatui::layout::Rect;
use ratatui::{Frame, Terminal};

pub struct Tui {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    mouse: bool,
}

fn enter(mouse: bool) -> Result<()> {
    terminal::enable_raw_mode()?;
    execute!(stdout(), EnterAlternateScreen, EnableBracketedPaste)?;
    if mouse {
        execute!(stdout(), EnableMouseCapture)?;
    }
    Ok(())
}

fn leave(mouse: bool) -> Result<()> {
    if mouse {
        execute!(stdout(), DisableMouseCapture)?;
    }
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
    /// `mouse` — ловить мышь (клик по прогрессу, колёсико). Мешает выделять текст мышкой;
    /// в Terminal.app это переключается в меню «Вид» (⌘R).
    pub fn new(mouse: bool) -> Result<Self> {
        enter(mouse)?;
        // альтернативный экран уже пуст, а первый кадр рисуется целиком
        let terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
        Ok(Self { terminal, mouse })
    }

    pub fn draw(&mut self, f: impl FnOnce(&mut Frame)) -> Result<()> {
        self.terminal.draw(f)?;
        Ok(())
    }

    pub fn restore(&mut self) -> Result<()> {
        leave(self.mouse)
    }

    /// Временно отдаёт терминал (например, для `sp login`).
    pub fn suspend(&mut self) -> Result<()> {
        leave(self.mouse)
    }

    pub fn resume(&mut self) -> Result<()> {
        enter(self.mouse)?;
        // полная перерисовка без clear(): тот спрашивает у терминала позицию курсора
        let size = self.terminal.size()?;
        self.terminal
            .resize(Rect::new(0, 0, size.width, size.height))?;
        Ok(())
    }
}
