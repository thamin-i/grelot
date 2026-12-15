//! F01. Exercise both content candidates without implementing product parsing.
#[test]
fn bounded_xml_and_unicode_url() {
    let source = "<a>https://bücher.example/</a>";
    let doc = roxmltree::Document::parse_with_options(
        source,
        roxmltree::ParsingOptions {
            nodes_limit: 4,
            ..Default::default()
        },
    )
    .unwrap();
    let destination = url::Url::parse(doc.root_element().text().unwrap()).unwrap();
    assert_eq!(destination.host_str(), Some("xn--bcher-kva.example"));
    assert!(
        roxmltree::Document::parse_with_options(
            source,
            roxmltree::ParsingOptions {
                nodes_limit: 1,
                ..Default::default()
            }
        )
        .is_err()
    );
}
