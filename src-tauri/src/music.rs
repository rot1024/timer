//! 休憩中に Apple Music を止めて、作業に戻ったら続きから鳴らす。
//! 音楽アプリの返事を待つ間にタイマーを止めないように、専用のスレッドでする。

use std::sync::mpsc::{channel, Sender};
use std::sync::OnceLock;

use crate::platform;

#[derive(Debug, Clone, Copy)]
pub enum Command {
    /// 鳴っていたら止める
    Pause,
    /// [`Command::Pause`] で止めたものだけ、続きから鳴らす
    Resume,
    /// 止めたことを忘れる（作業に戻らずに休憩を終えたとき）
    Forget,
}

pub fn send(command: Command) {
    static WORKER: OnceLock<Sender<Command>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let mut paused = false;
            for command in receiver {
                match command {
                    Command::Pause => paused |= platform::pause_music(),
                    Command::Resume if std::mem::take(&mut paused) => platform::resume_music(),
                    Command::Resume => {}
                    Command::Forget => paused = false,
                }
            }
        });
        sender
    });
    let _ = worker.send(command);
}
