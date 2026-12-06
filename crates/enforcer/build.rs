#[allow(dead_code)]
#[path = "src/lib.rs"]
mod checker;

fn main() {
    checker::enforce();
}
