use super::*;

const INDEX_TEXT: &str = r#"
schema_version = 1
name = "team"

[[presets]]
name = "base"
version = "1.0.0"
path = "presets/base-1.toml"

[[presets]]
name = "base"
version = "2.0.0"
path = "presets/base-2.toml"

[[extensions]]
name = "review"
version = "0.1.0"
path = "extensions/review"
"#;

const PRESET: &str = r#"
schema_version = 1
name = "base"
version = "1.0.0"

[[verifications]]
id = "test"
stage = "verify"
argv = ["make", "test"]
criterion = "Makefile"
"#;

const EXTENSION: &str = r#"
schema_version = 1
id = "review"
version = "0.1.0"

[[skills]]
name = "checklist"
kind = "playbook"
path = "checklist.md"

[[verifications]]
id = "review-lint"
stage = "verify"
argv = ["make", "review-lint"]
criterion = "Makefile"
"#;

fn snapshot(files: &[(&str, &str)]) -> Snapshot {
    let mut snapshot = Snapshot::default();
    for (path, text) in files {
        snapshot.insert(path, text.as_bytes().to_vec()).unwrap();
    }
    snapshot
}

fn team(preset: &str) -> Catalog {
    let second = PRESET.replace("1.0.0", "2.0.0");
    Catalog::open(
        Origin::Policy {
            path: "catalog".into(),
        },
        snapshot(&[
            (INDEX, INDEX_TEXT),
            ("presets/base-1.toml", preset),
            ("presets/base-2.toml", &second),
            ("extensions/review/extension.toml", EXTENSION),
            ("extensions/review/checklist.md", "# Review\n"),
        ]),
    )
    .unwrap()
}

#[test]
fn builtin_presets_resolve_and_validate() {
    let catalog = Catalog::builtin().unwrap();
    let names = catalog
        .presets()
        .into_iter()
        .map(|(summary, problem)| {
            assert_eq!(problem, None);
            assert!(summary.digest.unwrap().starts_with("sha256:"));
            summary.name
        })
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "rust-cli",
            "rust-cli",
            "node-ts-lib",
            "python-uv",
            "go-module",
            "go-module",
            "java-maven",
            "java-maven"
        ]
    );
    let rust = catalog.preset("rust-cli", Some("1.0.0"), None).unwrap();
    assert_eq!(rust.preset.verifications.len(), 3);
    assert!(rust.preset.workflow.is_some());
    assert_eq!(rust.preset.gates[0].mode, GateMode::Warning);
}

#[test]
fn new_builtin_versions_leave_old_pins_unchanged() {
    let catalog = Catalog::builtin().unwrap();
    for (name, digest) in [
        (
            "rust-cli",
            "sha256:8d77f269b17f72fd6ded09f02fcdb17a84986c577b381d9e53f7cb4114bda77a",
        ),
        (
            "go-module",
            "sha256:dbe88b16f4d993e64e94bb5611e2a0bd22b5e8a7b177a925fd807d1ec062b979",
        ),
        (
            "java-maven",
            "sha256:f7482cbfe1380171064ed913130508af12f29d316383afc6b7d98c1d07ea1cc0",
        ),
    ] {
        let old = catalog.preset(name, Some("1.0.0"), None).unwrap();
        assert_eq!(old.digest, digest);
        assert!(
            old.preset
                .verifications
                .iter()
                .all(|v| v.resources.is_none())
        );
        let new = catalog.preset(name, Some("1.1.0"), None).unwrap();
        assert_ne!(new.digest, old.digest);
        for verifier in &new.preset.verifications {
            let resources = verifier.resources.unwrap();
            assert!(resources.memory_mib.unwrap() > 256);
            assert!(resources.work_mib.is_some());
        }
        assert!(catalog.preset(name, None, None).is_err());
    }
    let rust = catalog.preset("rust-cli", Some("1.1.0"), None).unwrap();
    assert_eq!(
        rust.preset.runners[0].image,
        "mcr.microsoft.com/devcontainers/rust:1"
    );
    let java = catalog.preset("java-maven", Some("1.1.0"), None).unwrap();
    let command = java.preset.verifications[0].argv.join(" ");
    assert!(command.starts_with("sh -c cp -R /repo /work/src && cd /work/src && "));
    assert!(command.contains("--offline -Dmaven.repo.local=/opt/m2"));
}

#[test]
fn pins_select_by_version_or_digest() {
    let catalog = team(PRESET);
    let first = catalog.preset("base", Some("1.0.0"), None).unwrap();
    let second = catalog.preset("base", Some("2.0.0"), None).unwrap();
    assert_ne!(first.digest, second.digest);
    let by_digest = catalog.preset("base", None, Some(&second.digest)).unwrap();
    assert_eq!(by_digest.preset.version, "2.0.0");
    let error = catalog
        .preset("base", Some("1.0.0"), Some(&second.digest))
        .err()
        .unwrap();
    assert!(error.to_string().contains("pinned digest"));
    let error = catalog.preset("base", None, None).err().unwrap();
    assert!(error.to_string().contains("several"));
    assert!(catalog.preset("other", Some("1.0.0"), None).is_err());
}

#[test]
fn presets_cannot_carry_operator_authority() {
    for authority in [
        "[delivery]\ntarget_ref = \"refs/heads/main\"\nrequired_verifiers = []\nindependent_review = false\n",
        "[[budgets]]\nname = \"x\"\n",
        "[retention]\npayload_days = 1\n",
        "[[runners]]\nimage = \"rust:1\"\npurpose = \"x\"\napproved = true\n",
    ] {
        let catalog = team(&format!("{PRESET}{authority}"));
        let error = catalog.preset("base", Some("1.0.0"), None).err().unwrap();
        assert!(error.to_string().contains("unknown field"), "{error}");
    }
}

#[test]
fn presets_reject_invalid_gates_and_workflows() {
    let gate = format!("{PRESET}[[gates]]\nverifier = \"lint\"\nmode = \"error\"\n");
    assert!(team(&gate).preset("base", Some("1.0.0"), None).is_err());
    let workflow =
        format!("{PRESET}[[workflow.stages]]\nstage = \"verify\"\nchecks = [\"lint\"]\n");
    assert!(team(&workflow).preset("base", Some("1.0.0"), None).is_err());
    let renamed = PRESET.replace("name = \"base\"", "name = \"other\"");
    assert!(team(&renamed).preset("base", Some("1.0.0"), None).is_err());
}

#[test]
fn extension_digest_covers_its_directory() {
    let catalog = team(PRESET);
    let extension = catalog.extension("review", Some("0.1.0"), None).unwrap();
    assert_eq!(extension.extension.skills[0].kind, SkillKind::Playbook);
    let changed = Catalog::open(
        Origin::Builtin,
        snapshot(&[
            (INDEX, INDEX_TEXT),
            ("extensions/review/extension.toml", EXTENSION),
            ("extensions/review/checklist.md", "# Review, changed\n"),
        ]),
    )
    .unwrap();
    let other = changed.extension("review", Some("0.1.0"), None).unwrap();
    assert_ne!(extension.digest, other.digest);
    let missing = Catalog::open(
        Origin::Builtin,
        snapshot(&[
            (INDEX, INDEX_TEXT),
            ("extensions/review/extension.toml", EXTENSION),
        ]),
    )
    .unwrap();
    assert!(missing.extension("review", Some("0.1.0"), None).is_err());
}

#[test]
fn index_rejects_duplicates_and_bad_paths() {
    let duplicate = INDEX_TEXT.replace("2.0.0", "1.0.0");
    assert!(Catalog::open(Origin::Builtin, snapshot(&[(INDEX, &duplicate)])).is_err());
    let escape = INDEX_TEXT.replace("presets/base-1.toml", "../base.toml");
    assert!(Catalog::open(Origin::Builtin, snapshot(&[(INDEX, &escape)])).is_err());
    assert!(Catalog::open(Origin::Builtin, snapshot(&[])).is_err());
}

#[test]
fn pins_need_a_version_or_a_well_formed_digest() {
    assert!(validate_pin("base", None, None).is_err());
    assert!(validate_pin("base", Some("1.0.0"), None).is_ok());
    assert!(validate_pin("base", None, Some("sha256:00")).is_err());
    let digest = format!("sha256:{}", "a".repeat(64));
    assert!(validate_pin("base", None, Some(&digest)).is_ok());
}
