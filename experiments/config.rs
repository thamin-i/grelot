//! F01. Check the candidate parser and derive path against synthetic data.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    enabled: bool,
}

#[test]
fn rejects_mistyped_inputs_with_a_span() {
    assert!(toml::from_str::<Fixture>("enabled = true").unwrap().enabled);
    let text = "enabled = 42";
    let error = toml::from_str::<Fixture>(text).err().unwrap();
    assert_eq!(&text[error.span().unwrap()], "42");
}
