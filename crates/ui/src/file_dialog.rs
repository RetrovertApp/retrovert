use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

#[derive(Default)]
pub struct PendingFileDialog {
    rx: Option<Receiver<Vec<PathBuf>>>,
}

impl PendingFileDialog {
    pub fn open_files(&mut self, initial_dir: Option<&Path>) -> bool {
        if self.rx.is_some() {
            return false;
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
        true
    }

    pub fn open_single_file(
        &mut self,
        title: &str,
        extensions: &str,
        initial_dir: Option<&Path>,
    ) -> bool {
        if self.rx.is_some() {
            return false;
        }
        let title = title.to_owned();
        let exts: Vec<String> = extensions
            .split(',')
            .map(|e| e.trim().trim_start_matches('.').to_owned())
            .filter(|e| !e.is_empty())
            .collect();
        let start_dir = initial_dir.map(Path::to_path_buf);
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let _ = thread::Builder::new()
            .name("retrovert-file-dialog".to_owned())
            .spawn(move || {
                let mut dialog = rfd::FileDialog::new().set_title(title);
                if let Some(dir) = start_dir {
                    dialog = dialog.set_directory(dir);
                }
                if !exts.is_empty() {
                    let refs: Vec<&str> = exts.iter().map(String::as_str).collect();
                    dialog = dialog.add_filter("Allowed files", &refs);
                }
                let picked = dialog.pick_file().into_iter().collect();
                let _ = tx.send(picked);
            });
        true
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_methods_return_false_while_dialog_is_pending() {
        let (_tx, rx) = mpsc::channel();
        let mut dialog = PendingFileDialog { rx: Some(rx) };
        assert!(!dialog.open_files(None));
        assert!(!dialog.open_single_file("GM.DLS Path", "dls", None));
    }
}
