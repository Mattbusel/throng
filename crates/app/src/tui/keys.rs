//! Keys while a turn runs: the terminal is in raw mode and a thread forwards
//! key presses (Esc to interrupt, answers to permission prompts).

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq)]
pub enum Key {
    Esc,
    CtrlC,
    Enter,
    Backspace,
    Char(char),
}

pub struct KeyReader {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl KeyReader {
    /// Start reading keys (raw mode on). None when stdin is not a terminal.
    pub fn start(tx: mpsc::UnboundedSender<Key>) -> Option<KeyReader> {
        crossterm::terminal::enable_raw_mode().ok()?;
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("throng-keys".into())
            .spawn(move || {
                while !s2.load(Ordering::Relaxed) {
                    match crossterm::event::poll(Duration::from_millis(40)) {
                        Ok(true) => {
                            if let Ok(Event::Key(KeyEvent { code, modifiers, kind, .. })) = crossterm::event::read() {
                                if kind == KeyEventKind::Release {
                                    continue;
                                }
                                let k = match code {
                                    KeyCode::Esc => Key::Esc,
                                    KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => Key::CtrlC,
                                    KeyCode::Enter => Key::Enter,
                                    KeyCode::Backspace => Key::Backspace,
                                    KeyCode::Char(c) => Key::Char(c),
                                    _ => continue,
                                };
                                if tx.send(k).is_err() {
                                    break;
                                }
                            }
                        }
                        Ok(false) => {}
                        Err(_) => break,
                    }
                }
            })
            .ok()?;
        Some(KeyReader { stop, thread: Some(thread) })
    }

    pub fn stop(mut self) {
        self.halt();
    }

    fn halt(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

impl Drop for KeyReader {
    fn drop(&mut self) {
        self.halt();
    }
}
