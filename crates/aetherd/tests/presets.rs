//! Gate 1, Phase 1 item 4: `[[models]]` in config.toml → `models.ini` (`--models-preset`).
//! * the INI uses the router's syntax: long flag names, unquoted values (F-32);
//! * a quantized KV cache gets `flash-attn = on` unless set; quantized V + `off` is rejected (F-02, F-34);
//! * raw per-model flags are appended verbatim, but values the router would misread are rejected,
//!   and so are keys aetherd or the router own (an unknown key stops the router, F-33);
//! * a hand-written models.ini is never overwritten.

use aetherd::config::Config;
use aetherd::paths::Paths;
use aetherd::presets::{self, HEADER};

fn parse(toml_text: &str) -> anyhow::Result<Config> {
    let c: Config = toml::from_str(toml_text)?;
    c.validate()?;
    Ok(c)
}

fn render(toml_text: &str) -> anyhow::Result<String> {
    presets::render(&parse(toml_text)?.models)
}

#[test]
fn renders_router_preset_syntax() {
    let ini = render(
        r#"
[[models]]
name = "qwen3-0.6b"
hf_repo = "ggml-org/Qwen3-0.6B-GGUF:Q8_0"
ctx_size = 8192
parallel = 2

[[models]]
name = "Local.Model_2"
path = "/Volumes/models/my models/q.gguf"
flags = { "--jinja" = false, temp = 0.7, n-gpu-layers = 99, chat-template = "chatml", context-shift = true }
"#,
    )
    .unwrap();
    let want = format!(
        "{HEADER}

[qwen3-0.6b]
hf-repo = ggml-org/Qwen3-0.6B-GGUF:Q8_0
ctx-size = 8192
parallel = 2

[Local.Model_2]
model = /Volumes/models/my models/q.gguf
chat-template = chatml
context-shift = true
jinja = false
n-gpu-layers = 99
temp = 0.7
"
    );
    assert_eq!(ini, want);
}

#[test]
fn quantized_cache_turns_flash_attention_on() {
    let base = "[[models]]\nname = \"m\"\nhf_repo = \"a/b:Q8_0\"\n";
    let ini = render(&format!("{base}cache_type_v = \"q8_0\"\n")).unwrap();
    assert!(ini.ends_with("cache-type-v = q8_0\nflash-attn = on\n"), "{ini}");
    let ini = render(&format!("{base}cache_type_k = \"q4_0\"\n")).unwrap();
    assert!(ini.ends_with("cache-type-k = q4_0\nflash-attn = on\n"), "{ini}");
    // An explicit choice is kept when it is known to work (F-34).
    let ini = render(&format!("{base}cache_type_k = \"q8_0\"\nflash_attn = \"off\"\n")).unwrap();
    assert!(ini.ends_with("cache-type-k = q8_0\nflash-attn = off\n"), "{ini}");
    let ini = render(&format!("{base}cache_type_v = \"q8_0\"\nflash_attn = \"auto\"\n")).unwrap();
    assert!(ini.ends_with("flash-attn = auto\n"), "{ini}");
    // Unquantized: nothing added.
    let ini = render(&format!("{base}cache_type_v = \"f16\"\n")).unwrap();
    assert!(!ini.contains("flash-attn"), "{ini}");
    // Quantized V with flash attention off fails to load (F-02): refuse it up front.
    let e = render(&format!("{base}cache_type_v = \"q8_0\"\nflash_attn = \"off\"\n")).unwrap_err();
    assert!(format!("{e:#}").contains("flash"), "{e:#}");
}

#[test]
fn rejects_what_the_router_would_misread_or_refuse() {
    let ok = "name = \"m\"\nhf_repo = \"a/b:Q8_0\"\n";
    let cases = [
        // source
        ("name = \"m\"\n", "hf_repo or path"),
        (
            "name = \"m\"\nhf_repo = \"a/b\"\npath = \"/x.gguf\"\n",
            "hf_repo or path",
        ),
        ("name = \"m\"\npath = \"rel/x.gguf\"\n", "absolute"),
        // names: section = model id; ':' and '/' are altered or ambiguous (F-32)
        ("name = \"org/name:q8\"\nhf_repo = \"a/b\"\n", "name"),
        ("name = \"\"\nhf_repo = \"a/b\"\n", "name"),
        ("name = \"*\"\nhf_repo = \"a/b\"\n", "name"),
        // values are literal to end of line (F-32)
        ("name = \"m\"\npath = \"/a\\nb.gguf\"\n", "path"),
        (
            &format!("{ok}flags = {{ chat-template = \"\\\"chatml\\\"\" }}\n"),
            "quote",
        ),
        (&format!("{ok}flags = {{ chat-template = \"a ; b\" }}\n"), "comment"),
        (&format!("{ok}flags = {{ chat-template = \"a # b\" }}\n"), "comment"),
        (&format!("{ok}flags = {{ chat-template = \" x\" }}\n"), "whitespace"),
        (&format!("{ok}flags = {{ chat-template = \"\" }}\n"), "empty"),
        (&format!("{ok}flags = {{ lora = [\"a\", \"b\"] }}\n"), "value"),
        // keys
        (&format!("{ok}flags = {{ \"Bad Key\" = 1 }}\n"), "flag name"),
        (&format!("{ok}flags = {{ ctx-size = 1 }}\n"), "ctx_size"),
        (&format!("{ok}flags = {{ hf-repo = \"x\" }}\n"), "reserved"),
        (&format!("{ok}flags = {{ model = \"/x\" }}\n"), "reserved"),
        (&format!("{ok}flags = {{ port = 1 }}\n"), "reserved"),
        (&format!("{ok}flags = {{ host = \"0.0.0.0\" }}\n"), "reserved"),
        (&format!("{ok}flags = {{ alias = \"x\" }}\n"), "reserved"),
        (&format!("{ok}flags = {{ api-key = \"x\" }}\n"), "reserved"),
        (&format!("{ok}flags = {{ models-max = 1 }}\n"), "reserved"),
        // typed fields
        (&format!("{ok}cache_type_v = \"q3_0\"\n"), "cache_type_v"),
        (&format!("{ok}ctx_size = 0\n"), "ctx_size"),
        (&format!("{ok}parallel = 0\n"), "parallel"),
    ];
    for (body, want) in cases {
        let text = format!("[[models]]\n{body}");
        let e = match parse(&text) {
            Ok(c) => presets::render(&c.models).map(|_| ()).unwrap_err(),
            Err(e) => e,
        };
        let msg = format!("{e:#}");
        assert!(msg.contains(want), "{text}\n→ {msg}\n(want {want:?})");
    }
    // Duplicate names.
    let e = parse("[[models]]\nname=\"m\"\nhf_repo=\"a/b\"\n[[models]]\nname=\"m\"\nhf_repo=\"c/d\"\n").unwrap_err();
    assert!(format!("{e:#}").contains("duplicate"), "{e:#}");
    // Unknown typed field (typo) is a config error, not an engine crash loop.
    assert!(parse("[[models]]\nname=\"m\"\nhf_repo=\"a/b\"\nctx=1\n").is_err());
    // [[models]] and an explicit engine.models_preset conflict.
    let e = parse("[engine]\nmodels_preset = \"/p.ini\"\n[[models]]\nname=\"m\"\nhf_repo=\"a/b\"\n").unwrap_err();
    assert!(format!("{e:#}").contains("models_preset"), "{e:#}");
}

#[test]
fn writes_models_ini_and_never_clobbers_a_hand_written_one() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let paths = Paths::from_root(d.path());
    paths.ensure().unwrap();
    let cfg = parse("[[models]]\nname = \"m\"\nhf_repo = \"a/b:Q8_0\"\n").unwrap();

    // No [[models]]: nothing is written and an existing file is left alone.
    assert_eq!(presets::write(&paths, &[]).unwrap(), None);
    assert!(!paths.default_preset.exists());

    let p = presets::write(&paths, &cfg.models).unwrap().unwrap();
    assert_eq!(p, paths.default_preset);
    assert!(std::fs::read_to_string(&p).unwrap().starts_with(HEADER));
    assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    // Regenerating our own file is fine.
    presets::write(&paths, &cfg.models).unwrap();

    // The engine is pointed at it.
    let args =
        aetherd::supervisor::build_args(&cfg.resolved_engine(), 1, &paths.engine_key, "k", &paths.default_preset);
    assert!(args.join(" ").contains(&format!("--models-preset {}", p.display())));

    // A hand-written models.ini is the user's: refuse, and leave it unchanged.
    std::fs::write(&p, "[mine]\nhf-repo = x/y\n").unwrap();
    let e = presets::write(&paths, &cfg.models).unwrap_err();
    assert!(format!("{e:#}").contains("hand-written"), "{e:#}");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "[mine]\nhf-repo = x/y\n");
}
