//! Scoped capability grants (ADR 0076 S1).
//!
//! The proofs the ADR names for this slice: the digest moves with a scope, an
//! unscoped capability renders distinctly, and a scoped request without its
//! scope is refused. Plain-name manifests keep the digest they had, which is
//! the read path for every grant written before scopes existed.

use std::collections::BTreeMap;

use omp_core::Str;
use omp_ext::{
	config::{DeploymentManifest, manifest_capability_digest},
	index::IndexRelease,
	scope::ConsentTier,
	trust::{capability_digest, parse_grant_requests, validate_grant_request},
};

fn parse(text: &str) -> DeploymentManifest {
	let manifest = DeploymentManifest::parse(text).expect("the manifest parses");
	manifest.validate().expect("the manifest validates");
	manifest
}

fn refusal(text: &str) -> String {
	DeploymentManifest::parse(text)
		.and_then(|manifest| manifest.validate())
		.expect_err("the manifest is refused")
		.detail
		.to_string()
}

const UNSCOPED: &str = r#"
id = "acme.tool"
entry = "acme_tool"
capabilities = ["env.exec", "env.blob"]
"#;

const SCOPED: &str = r#"
id = "acme.tool"
entry = "acme_tool"
capabilities = ["env.exec", "env.blob"]

[scopes]
"env.exec" = ["git", "gh"]
"#;

fn atoms(manifest: &DeploymentManifest, selected: &[&str]) -> Vec<String> {
	let selected = selected
		.iter()
		.map(|name| Str::new(*name))
		.collect::<Vec<_>>();
	manifest
		.project(&selected)
		.expect("the projection builds")
		.declared
		.atoms()
		.iter()
		.map(|atom| atom.as_str().to_owned())
		.collect()
}

#[test]
fn a_manifest_without_scopes_keeps_the_digest_of_its_plain_names() {
	let manifest = parse(UNSCOPED);
	let projection = manifest.project(&[]).expect("projects");
	assert_eq!(
		projection.capability_digest,
		capability_digest([Str::new("env.blob"), Str::new("env.exec")], []),
		"an unscoped manifest hashes exactly its names"
	);
	assert!(!projection.declared.has_scoped());
	assert_eq!(atoms(&manifest, &[]), ["env.blob", "env.exec"]);
}

#[test]
fn a_scope_moves_the_capability_digest_and_entry_order_does_not() {
	let unscoped = parse(UNSCOPED);
	let scoped = parse(SCOPED);
	let reordered = parse(&SCOPED.replace("[\"git\", \"gh\"]", "[\"gh\", \"git\"]"));
	let narrower = parse(&SCOPED.replace("[\"git\", \"gh\"]", "[\"git\"]"));

	let digest =
		|manifest: &DeploymentManifest| manifest.project(&[]).expect("projects").capability_digest;
	assert_ne!(digest(&scoped), digest(&unscoped), "a scope changes the consented digest");
	assert_ne!(digest(&narrower), digest(&scoped), "narrowing a scope changes the digest");
	assert_eq!(digest(&reordered), digest(&scoped), "entry order is not a change");

	assert_ne!(
		manifest_capability_digest(&scoped).expect("graph digest"),
		manifest_capability_digest(&unscoped).expect("graph digest"),
		"the signed capability graph covers the scope too"
	);
	assert_eq!(
		manifest_capability_digest(&reordered).expect("graph digest"),
		manifest_capability_digest(&scoped).expect("graph digest"),
	);
}

#[test]
fn a_scoped_capability_is_one_atom_per_entry() {
	assert_eq!(atoms(&parse(SCOPED), &[]), ["env.blob", "env.exec=gh", "env.exec=git"]);
}

#[test]
fn unscoped_and_scoped_capabilities_render_distinctly() {
	let lines = parse(SCOPED)
		.project(&[])
		.expect("projects")
		.declared
		.consent_lines();
	let exec = lines
		.iter()
		.find(|line| line.capability == "env.exec")
		.expect("exec line");
	let blob = lines
		.iter()
		.find(|line| line.capability == "env.blob")
		.expect("blob line");
	assert_eq!(exec.tier, ConsentTier::Scoped);
	assert_eq!(exec.text, "run: `gh`, `git`");
	assert_eq!(blob.tier, ConsentTier::Plain);

	let unscoped = parse(UNSCOPED)
		.project(&[])
		.expect("projects")
		.declared
		.consent_lines();
	let exec = unscoped
		.iter()
		.find(|line| line.capability == "env.exec")
		.expect("exec line");
	assert_eq!(
		exec.text,
		"run any program (unscoped: deprecated, scope it in [scopes]; ADR 0076 O2)"
	);
	assert_eq!(exec.tier, ConsentTier::Unscoped);
}

#[test]
fn a_scope_must_name_a_declared_scopable_capability_and_valid_entries() {
	assert!(
		refusal(
			"id = \"a\"\nentry = \"a\"\ncapabilities = [\"env.blob\"]\n[scopes]\n\"env.exec\" = \
			 [\"git\"]\n"
		)
		.contains("is not in `capabilities`")
	);
	assert!(
		refusal(
			"id = \"a\"\nentry = \"a\"\ncapabilities = [\"env.blob\"]\n[scopes]\n\"env.blob\" = \
			 [\"x\"]\n"
		)
		.contains("has no natural scope")
	);
	assert!(
		refusal(
			"id = \"a\"\nentry = \"a\"\ncapabilities = [\"env.exec\"]\n[scopes]\n\"env.exec\" = []\n"
		)
		.contains("empty scope")
	);
	assert!(
		refusal(
			"id = \"a\"\nentry = \"a\"\ncapabilities = [\"env.exec\"]\n[scopes]\n\"env.exec\" = \
			 [\"/bin/git\"]\n"
		)
		.contains("not a program name")
	);
}

#[test]
fn a_feature_scope_applies_only_while_the_feature_is_selected() {
	let manifest = parse(concat!(
		"id = \"a\"\nentry = \"a\"\ncapabilities = [\"env.blob\"]\n",
		"[features.review]\nentry = \"a.review\"\ncapabilities = [\"env.exec\"]\n",
		"[features.review.scopes]\n\"env.exec\" = [\"git\"]\n",
	));
	assert_eq!(atoms(&manifest, &[]), ["env.blob"]);
	assert_eq!(atoms(&manifest, &["review"]), ["env.blob", "env.exec=git"]);

	let unselected = manifest.project(&[]).expect("projects").capability_digest;
	let selected = manifest
		.project(&[Str::new("review")])
		.expect("projects")
		.capability_digest;
	assert_ne!(unselected, selected);
}

#[test]
fn a_feature_scope_must_name_a_capability_of_its_own_feature() {
	let text = concat!(
		"id = \"a\"\nentry = \"a\"\ncapabilities = [\"env.exec\"]\n",
		"[features.review]\nentry = \"a.review\"\ncapabilities = [\"env.blob\"]\n",
		"[features.review.scopes]\n\"env.exec\" = [\"git\"]\n",
	);
	assert!(refusal(text).contains("is not in `capabilities`"));
}

fn grant(text: &str) -> omp_ext::trust::GrantRequest {
	parse_grant_requests(text)
		.expect("the request parses")
		.into_iter()
		.next()
		.expect("one request")
}

#[test]
fn a_scoped_capability_is_granted_only_by_its_exact_scope() {
	let declared = parse(SCOPED)
		.project(&[])
		.expect("projects")
		.declared
		.atoms();

	assert!(
		validate_grant_request(&grant("omp.tool:env.exec,env.blob"), declared.clone()).is_err(),
		"a bare name does not grant a scoped capability"
	);
	assert!(
		validate_grant_request(&grant("omp.tool:*"), declared.clone()).is_err(),
		"`*` does not grant a scoped manifest"
	);
	assert_eq!(
		validate_grant_request(
			&grant("omp.tool:env.exec=git,env.exec=gh,env.blob"),
			declared.clone()
		),
		Ok(true),
		"the exact atoms grant the manifest"
	);
	assert_eq!(
		validate_grant_request(&grant("omp.tool:env.exec=git,env.blob"), declared.clone()),
		Ok(false),
		"a partial scope is not an exact grant"
	);
	assert!(
		validate_grant_request(
			&grant("omp.tool:env.exec=git,env.exec=gh,env.blob,env.net"),
			declared
		)
		.is_err(),
		"an undeclared scope is refused"
	);
}

#[test]
fn an_unscoped_manifest_keeps_its_plain_name_grants_and_star() {
	let declared = parse(UNSCOPED)
		.project(&[])
		.expect("projects")
		.declared
		.atoms();
	assert_eq!(
		validate_grant_request(&grant("omp.tool:env.exec,env.blob"), declared.clone()),
		Ok(true),
		"plain names still grant an unscoped manifest"
	);
	assert_eq!(validate_grant_request(&grant("omp.tool:*"), declared), Ok(true));
}

#[test]
fn a_signed_scoped_release_reproduces_its_graph_digest_through_the_index() {
	let manifest = parse(SCOPED);
	let projection = manifest.project(&[]).expect("projects");
	let release = |scopes: BTreeMap<Str, Vec<Str>>| IndexRelease {
		version: Str::new_static("1.0.0"),
		manifest_digest: Str::new_static("b3:manifest"),
		manifest_capability_digest: manifest_capability_digest(&manifest).expect("graph digest"),
		capability_digest: projection.capability_digest.clone(),
		requires: Vec::new(),
		capabilities: manifest.capabilities.clone(),
		features: BTreeMap::new(),
		declarations: Vec::new(),
		attested: true,
		yanked: false,
		shadows: Vec::new(),
		artifacts: Vec::new(),
		scopes,
	};

	let signed = release(manifest.scopes.clone());
	assert_eq!(
		manifest_capability_digest(&signed.deployment_manifest()).expect("graph digest"),
		signed.manifest_capability_digest,
		"the index rebuilds the scopes it signs"
	);

	let dropped = release(BTreeMap::new());
	assert_ne!(
		manifest_capability_digest(&dropped.deployment_manifest()).expect("graph digest"),
		dropped.manifest_capability_digest,
		"a release that dropped its scopes fails the canonical digest check"
	);
}
