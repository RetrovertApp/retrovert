//! Compiles `rv.pdm` into zero-copy Rust bindings via `msgc`.

fn main() {
    msgc::build("rv.pdm");
}
