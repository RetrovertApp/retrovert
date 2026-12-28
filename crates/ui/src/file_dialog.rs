use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

#[derive(Default)]
pub struct PendingFileDialog {
    rx: Option<Receiver<Vec<PathBuf>>>,
}

impl PendingFileDialog {
    pub fn is_pending(&self) -> bool {
        self.rx.is_some()
    }

    pub fn open_files(&mut self, initial_dir: Option<&Path>) {
        if self.rx.is_some() {
            return;
        }
        let start_dir = initial_dir.map(Path::to_path_buf);
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let _ = thread::Builder::new()
            .name("retrovert-file-dialog".to_owned())
            .spawn(move || {
                let mut dialog = rfd::FileDialog::new().set_title("Open Music Module");
                if let Some(dir) = start_dir {
                    dialog = dialog.set_directory(dir);
                }
                let picked = dialog.pick_files().unwrap_or_default();
                let _ = tx.send(picked);
            });
    }

    pub fn poll(&mut self) -> Option<Vec<PathBuf>> {
        let rx = self.rx.as_ref()?;
        match rx.try_recv() {
            Ok(paths) => {
                self.rx = None;
                Some(paths)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.rx = None;
                Some(Vec::new())
            }
        }
    }
}
