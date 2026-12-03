use prt_core::*;

const SAMPLE: &str = r##"{"kind":"template","template":{"version":1,
  "page":{"width":100,"height":150},
  "items":[
    {"type":"text","x":5,"y":5,"width":60,"height":8,"text":"你好"},
    {"type":"barcode","x":5,"y":20,"width":30,"height":30,"format":"qrcode","value":"abc"},
    {"type":"rect","x":1,"y":1,"width":98,"height":148,"color":"#000"}
  ]}}"##;

#[test] fn parses_sample_with_defaults() {
    let c: Content = serde_json::from_str(SAMPLE).unwrap();
    let Content::Template { template } = c else { panic!() };
    assert_eq!(template.items.len(), 3);
    let Item::Text { font_size, color, .. } = &template.items[0] else { panic!() };
    assert_eq!(*font_size, 10.0);
    assert_eq!(color, "#000000");
}
#[test] fn landscape_swaps_size() {
    let p: Page = serde_json::from_str(r#"{"width":100,"height":150,"orientation":"landscape"}"#).unwrap();
    assert_eq!(p.size_mm(), (150.0, 100.0));
}
#[test] fn mm_to_pt_is_exact_for_one_inch() { assert!((mm_to_pt(25.4) - 72.0).abs() < 1e-4); }
#[test] fn sample_is_valid() { validate(&serde_json::from_str(SAMPLE).unwrap()).unwrap(); }
#[test] fn unknown_item_type_fails_to_parse() {
    assert!(serde_json::from_str::<Item>(r#"{"type":"video","x":0,"y":0}"#).is_err());
}
#[test] fn rejects_bad_values_with_path() {
    let cases = [
        (SAMPLE.replace(r#""version":1"#, r#""version":2"#), "template.version"),
        (SAMPLE.replace(r#""width":100"#, r#""width":0"#), "template.page.width"),
        (SAMPLE.replace(r#""width":100"#, r#""width":5001"#), "template.page.width"),
        (SAMPLE.replace(r#""width":60"#, r#""width":-1"#), "template.items[0].width"),
        (SAMPLE.replace(r##""color":"#000""##, r#""color":"red""#), "template.items[2].color"),
        (SAMPLE.replace(r#""value":"abc""#, r#""value":"""#), "template.items[1].value"),
    ];
    for (json, path) in cases {
        let err = validate(&serde_json::from_str(&json).unwrap()).unwrap_err();
        assert_eq!(err.path, path);
    }
}
#[test] fn rejects_too_many_items() {
    let mut c: Content = serde_json::from_str(SAMPLE).unwrap();
    if let Content::Template { template } = &mut c {
        let first = template.items[0].clone();
        template.items = vec![first; 2001];
    }
    assert_eq!(validate(&c).unwrap_err().path, "template.items");
}
#[test] fn rejects_nan() {   // NaN 不能出现在 JSON 里，直接构造
    let c = Content::Html { html: "<p>x</p>".into(),
        page: HtmlPage { width: f32::NAN, height: 100.0, orientation: Orientation::Portrait, margin_mm: 10.0 } };
    assert_eq!(validate(&c).unwrap_err().path, "page.width");
}
#[test] fn colors() {
    assert_eq!(parse_color("#fff"), Some([255, 255, 255, 255]));
    assert_eq!(parse_color("#10203040"), Some([16, 32, 48, 64]));
    assert_eq!(parse_color("red"), None);
}
