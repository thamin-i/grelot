//! Supply the same XML offered to GIO to the independent test parser.
use grelot_protocol::{control::Endpoint, notifications};
fn main() {
    println!("{}", notifications::introspection());
    println!("{}", Endpoint::new("fixture_01").unwrap().introspection());
}
