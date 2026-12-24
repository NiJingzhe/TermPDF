pub mod app;
pub mod cli;
#[cfg(unix)]
pub mod control;
#[cfg(not(unix))]
pub mod control {
    use serde_json::Value;
    use std::io;
    use std::path::Path;

    pub struct ControlServer;

    impl ControlServer {
        pub fn bind(_path: &Path) -> io::Result<Self> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "control socket is only available on Unix platforms",
            ))
        }

        pub fn poll(&mut self) -> io::Result<Vec<Value>> {
            Ok(Vec::new())
        }

        pub fn send(&mut self, _event: &Value) {}
    }
}
pub mod document;
pub mod kitty;
pub mod layout;
pub mod marks;
pub mod pdf;
pub mod pdfium_bundle;
pub mod platform;
pub mod reference;
pub mod render;
pub mod search;
pub mod term_pixels;
pub mod ui;
