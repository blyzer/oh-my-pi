//! `enum-str-table` / `enum-display-table`: hand-written enum↔string tables.
//!
//! ADR 0035 says enum/string tables derive from `strum`; they are never
//! hand-written `match` blocks. Hundreds of existing sites predate the rule, so
//! these two rules are **counted** per crate against a committed baseline
//! (`baselines/enum-tables.toml`, see [`crate::ratchet`]) instead of reported
//! one by one. Neither runs in the default `lintx` pass.
//!
//! # What counts
//!
//! A `match` with at least two non-wildcard arms that is *purely a table*:
//!
//! - **enum → string**: every non-wildcard arm pattern is an enum-variant
//!   pattern (`Self::A`, `Kind::B(..)`, `Kind::C { .. }`, or `|`/`&`
//!   combinations of them; a variant path has at least two segments and an
//!   `UpperCamel` tail), and every arm value is a string literal. Accepted
//!   value shapes: `"a"`, `{ "a" }`, `Str::from("a")` (also `Cow::Borrowed`,
//!   `Cow::from`, `Str::new`, `String::from`), `"a".into()` (also
//!   `.to_owned()`, `.to_string()`, `.fmt(f)`), `f.write_str("a")`,
//!   `f.pad("a")` and `write!(f, "a")` / `writeln!(f, "a")` with no
//!   placeholder. A wildcard arm may return anything.
//! - **string → enum**: every non-wildcard arm pattern is a string literal (or
//!   an or-pattern of them) and every arm value is an enum-variant path or
//!   constructor, optionally wrapped in `Some(..)`/`Ok(..)` or a record
//!   expression.
//!
//! The rule is syntactic: it cannot see types, so a bare variant imported with
//! `use Kind::*` is not recognised. One finding per `match`.
//!
//! Findings split by where the `match` sits:
//!
//! - `enum-display-table`: an enum → string table inside `fn fmt` of an `impl
//!   Display`;
//! - `enum-str-table`: every other table.
//!
//! # Allowed: data keyed by an enum
//!
//! ADR 0035 council ruling (2026-12-16): glyph or SQL data keyed by an enum is
//! allowed, not a `strum` migration. Such a table never counts when any of
//! these holds:
//!
//! - an arm literal holds a non-ASCII character or a `\u{…}` escape (glyphs,
//!   box drawing, icon-font code points);
//! - the enclosing function name has an `icon`, `glyph`, `symbol`, `emoji`,
//!   `sigil`, `gutter`, `bullet`, `chrome` or `sql` word (`status_icon`,
//!   `sql`);
//! - an arm literal is a whole SQL statement (starts with `SELECT`, `INSERT`,
//!   `UPDATE`, `DELETE`, `CREATE`, `ALTER`, `DROP`, `PRAGMA` or `WITH` followed
//!   by whitespace, any case).
//!
//! # Scope and escapes
//!
//! Test code never counts (`#[test]` functions and `cfg(test)` items; in
//! [`crate::ratchet`] also `tests/`, `benches/`, `examples/`, `build.rs` and
//! `tests.rs`/`*_tests.rs` files). A table that is genuinely not a `strum`
//! candidate may carry `// lintx-allow: enum-str-table <reason>` (or
//! `enum-display-table`) on the `match` line or the line above.
use std::ops::Range;

use ra_ap_syntax::{
	AstNode,
	ast::{self, HasArgList, HasName},
};

use super::error_format::{allowed, in_test_code};
use crate::{
	fix::PathFix,
	lint::{Diagnosis, FileContext, Lint, RealtimeSink},
};

/// The `enum-str-table` lint; no configuration.
pub struct EnumStrTable;
/// The `enum-display-table` lint; no configuration.
pub struct EnumDisplayTable;

/// One counted table of either rule.
pub struct Finding {
	span:    Range<usize>,
	message: String,
}

impl Diagnosis for Finding {
	fn span(&self) -> Range<usize> {
		self.span.clone()
	}

	fn message(&self) -> String {
		self.message.clone()
	}

	fn autofixable(&self) -> bool {
		false
	}

	fn fix(self) -> Option<PathFix> {
		None
	}
}

/// Function-name words that mark glyph or SQL data keyed by an enum.
const DATA_NAME_WORDS: &[&str] =
	&["icon", "glyph", "symbol", "emoji", "sigil", "gutter", "bullet", "chrome", "sql"];

/// Leading keywords of a whole SQL statement literal.
const SQL_KEYWORDS: &[&str] =
	&["select", "insert", "update", "delete", "create", "alter", "drop", "pragma", "with"];

/// Calls that wrap a string literal without changing it.
const STR_CONSTRUCTORS: &[&str] =
	&["Str::from", "Cow::Borrowed", "Str::new", "String::from", "Cow::from"];

/// Methods that turn a literal receiver into the table value.
const LITERAL_METHODS: &[&str] = &["into", "to_owned", "to_string", "fmt"];

/// Methods that write their only literal argument to a formatter.
const SINK_METHODS: &[&str] = &["write_str", "pad"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Direction {
	EnumToStr,
	StrToEnum,
}

/// A `match` that is purely a table, before the rule split.
struct Table {
	span:       Range<usize>,
	direction:  Direction,
	in_display: bool,
}

impl Lint for EnumStrTable {
	type Instance = Finding;

	const NAME: &'static str = "enum-str-table";

	fn detect(&self, ctx: &FileContext<'_>, sink: &mut RealtimeSink<'_, Finding>) {
		for table in tables(ctx) {
			if table.in_display && table.direction == Direction::EnumToStr {
				continue;
			}
			if allowed(ctx, &table.span, Self::NAME) {
				continue;
			}
			let message = match table.direction {
				Direction::EnumToStr => {
					"hand-written enum → string table; derive it with `strum` (`IntoStaticStr`, \
					 `AsRefStr` or `Display`)"
				},
				Direction::StrToEnum => {
					"hand-written string → enum table; derive it with `strum` (`EnumString`)"
				},
			};
			sink.push(Finding { span: table.span, message: message.to_owned() });
		}
	}
}

impl Lint for EnumDisplayTable {
	type Instance = Finding;

	const NAME: &'static str = "enum-display-table";

	fn detect(&self, ctx: &FileContext<'_>, sink: &mut RealtimeSink<'_, Finding>) {
		for table in tables(ctx) {
			if !(table.in_display && table.direction == Direction::EnumToStr)
				|| allowed(ctx, &table.span, Self::NAME)
			{
				continue;
			}
			sink.push(Finding {
				span:    table.span,
				message: "hand-written `Display` table over an enum; derive `strum::Display` \
				          (`#[strum(serialize = \"…\")]`)"
					.to_owned(),
			});
		}
	}
}

/// Every pure enum↔string `match` outside test code and not data keyed by an
/// enum.
fn tables(ctx: &FileContext<'_>) -> Vec<Table> {
	let mut found = Vec::new();
	for node in ctx.tree.syntax().descendants() {
		let Some(expr) = ast::MatchExpr::cast(node.clone()) else {
			continue;
		};
		let Some((direction, literals)) = table_shape(&expr) else {
			continue;
		};
		if in_test_code(&node) {
			continue;
		}
		let function = node.ancestors().find_map(ast::Fn::cast);
		let name = function
			.as_ref()
			.and_then(|function| function.name())
			.map(|name| name.text().to_string())
			.unwrap_or_default();
		if is_keyed_data(&name, &literals) {
			continue;
		}
		let range = node.text_range();
		found.push(Table {
			span: usize::from(range.start())..usize::from(range.end()),
			direction,
			in_display: function.as_ref().is_some_and(is_display_fmt),
		});
	}
	found
}

/// Direction and arm literals when `expr` is purely a table.
fn table_shape(expr: &ast::MatchExpr) -> Option<(Direction, Vec<String>)> {
	let arms: Vec<ast::MatchArm> = expr.match_arm_list()?.arms().collect();
	if arms.iter().any(|arm| arm.guard().is_some()) {
		return None;
	}
	let core: Vec<&ast::MatchArm> = arms
		.iter()
		.filter(|arm| !matches!(arm.pat(), Some(ast::Pat::WildcardPat(_))))
		.collect();
	if core.len() < 2 {
		return None;
	}
	let to_string: Option<Vec<String>> = core
		.iter()
		.map(|arm| {
			let (pat, value) = (arm.pat()?, arm.expr()?);
			if variant_pat(&pat) {
				string_value(&value)
			} else {
				None
			}
		})
		.collect();
	if let Some(literals) = to_string {
		return Some((Direction::EnumToStr, literals));
	}
	let to_enum: Option<Vec<Vec<String>>> = core
		.iter()
		.map(|arm| {
			let (pat, value) = (arm.pat()?, arm.expr()?);
			if variant_value(&value) {
				string_pat(&pat)
			} else {
				None
			}
		})
		.collect();
	to_enum.map(|literals| (Direction::StrToEnum, literals.into_iter().flatten().collect()))
}

/// Whether the table is glyph or SQL data keyed by an enum (allowed).
fn is_keyed_data(function: &str, literals: &[String]) -> bool {
	if literals
		.iter()
		.any(|literal| !literal.is_ascii() || literal.contains("\\u{"))
	{
		return true;
	}
	if function
		.split('_')
		.any(|word| DATA_NAME_WORDS.contains(&word.to_ascii_lowercase().as_str()))
	{
		return true;
	}
	literals.iter().any(|literal| is_sql_statement(literal))
}

/// `"SELECT …"`, `"insert into …"`: a keyword then whitespace.
fn is_sql_statement(literal: &str) -> bool {
	let Some(body) = literal
		.trim_start_matches('r')
		.trim_matches('#')
		.strip_prefix('"')
	else {
		return false;
	};
	let body = body.trim_start();
	let word_end = body.find(char::is_whitespace);
	word_end.is_some_and(|end| {
		let word = body[..end].to_ascii_lowercase();
		SQL_KEYWORDS.contains(&word.as_str())
	})
}

/// Whether `function` is `fn fmt` of an `impl … Display for …`.
fn is_display_fmt(function: &ast::Fn) -> bool {
	if function
		.name()
		.is_none_or(|name| name.text().to_string() != "fmt")
	{
		return false;
	}
	function
		.syntax()
		.ancestors()
		.skip(1)
		.find_map(ast::Impl::cast)
		.and_then(|implementation| implementation.trait_())
		.is_some_and(|tr| {
			let text = tr.syntax().text().to_string();
			text
				.rsplit("::")
				.next()
				.is_some_and(|tail| tail.trim() == "Display")
		})
}

/// `UpperCamel`: leading capital, ASCII alphanumerics, at least one lowercase —
/// or a single capital letter, which real enums use for variants (`Self::L`,
/// `SupportLang::C`). Multi-letter all-caps names (`Self::MAX`) stay excluded:
/// they are associated constants, not variants.
fn is_camel(name: &str) -> bool {
	let mut chars = name.chars();
	chars.next().is_some_and(|first| first.is_ascii_uppercase())
		&& name.chars().all(|c| c.is_ascii_alphanumeric())
		&& (name.chars().count() == 1 || name.chars().any(|c| c.is_ascii_lowercase()))
}

/// A path with at least two segments whose tail is `UpperCamel`.
fn is_variant_path(path: &ast::Path) -> bool {
	let segments: Vec<ast::PathSegment> = path.segments().collect();
	segments.len() >= 2
		&& segments
			.last()
			.and_then(|segment| segment.name_ref())
			.is_some_and(|name| is_camel(&name.text().to_string()))
}

fn variant_pat(pat: &ast::Pat) -> bool {
	match pat {
		ast::Pat::PathPat(inner) => inner.path().is_some_and(|path| is_variant_path(&path)),
		ast::Pat::TupleStructPat(inner) => inner.path().is_some_and(|path| is_variant_path(&path)),
		ast::Pat::RecordPat(inner) => inner.path().is_some_and(|path| is_variant_path(&path)),
		ast::Pat::RefPat(inner) => inner.pat().is_some_and(|pat| variant_pat(&pat)),
		ast::Pat::OrPat(inner) => {
			let mut pats = inner.pats().peekable();
			pats.peek().is_some() && pats.all(|pat| variant_pat(&pat))
		},
		_ => false,
	}
}

/// Literal texts of a string pattern, or of an or-pattern of string patterns.
fn string_pat(pat: &ast::Pat) -> Option<Vec<String>> {
	match pat {
		ast::Pat::LiteralPat(inner) => {
			let literal = inner.literal()?;
			matches!(literal.kind(), ast::LiteralKind::String(_))
				.then(|| vec![literal.syntax().text().to_string()])
		},
		ast::Pat::OrPat(inner) => {
			let mut all = Vec::new();
			for pat in inner.pats() {
				all.extend(string_pat(&pat)?);
			}
			(!all.is_empty()).then_some(all)
		},
		_ => None,
	}
}

fn variant_value(expr: &ast::Expr) -> bool {
	match expr {
		ast::Expr::PathExpr(inner) => inner.path().is_some_and(|path| is_variant_path(&path)),
		ast::Expr::RecordExpr(_) => true,
		ast::Expr::BlockExpr(block) => sole_tail(block).is_some_and(|tail| variant_value(&tail)),
		ast::Expr::CallExpr(call) => {
			let Some(callee) = call.expr() else {
				return false;
			};
			if matches!(callee.syntax().text().to_string().as_str(), "Some" | "Ok") {
				return call
					.arg_list()
					.and_then(sole_arg)
					.is_some_and(|arg| variant_value(&arg));
			}
			match callee {
				ast::Expr::PathExpr(path) => path.path().is_some_and(|path| is_variant_path(&path)),
				_ => false,
			}
		},
		_ => false,
	}
}

/// The literal text of a table value, when the arm is just a string.
fn string_value(expr: &ast::Expr) -> Option<String> {
	match expr {
		ast::Expr::Literal(_) => string_literal(expr),
		ast::Expr::BlockExpr(block) => string_value(&sole_tail(block)?),
		ast::Expr::CallExpr(call) => {
			let callee = call.expr()?.syntax().text().to_string();
			if !STR_CONSTRUCTORS.contains(&callee.as_str()) {
				return None;
			}
			string_literal(&sole_arg(call.arg_list()?)?)
		},
		ast::Expr::MethodCallExpr(call) => {
			let name = call.name_ref()?.text().to_string();
			if LITERAL_METHODS.contains(&name.as_str()) {
				return string_literal(&call.receiver()?);
			}
			if SINK_METHODS.contains(&name.as_str()) {
				return string_literal(&sole_arg(call.arg_list()?)?);
			}
			None
		},
		ast::Expr::MacroExpr(mac) => write_literal(&mac.macro_call()?),
		_ => None,
	}
}

/// `write!(f, "literal")` / `writeln!(f, "literal")` without a placeholder.
fn write_literal(call: &ast::MacroCall) -> Option<String> {
	let name = call.path()?.syntax().text().to_string();
	if !matches!(name.as_str(), "write" | "writeln") {
		return None;
	}
	let tree = call.token_tree()?.syntax().text().to_string();
	let inner = tree.strip_prefix('(')?.strip_suffix(')')?;
	let (target, rest) = inner.split_once(',')?;
	let literal = rest.trim();
	(target.trim() == "f" && is_plain_string(literal) && !literal.contains('{'))
		.then(|| literal.to_owned())
}

/// A single `"…"` literal with no unescaped inner quote.
fn is_plain_string(text: &str) -> bool {
	let Some(inner) = text
		.strip_prefix('"')
		.and_then(|rest| rest.strip_suffix('"'))
	else {
		return false;
	};
	let mut chars = inner.chars();
	while let Some(c) = chars.next() {
		match c {
			'\\' => {
				chars.next();
			},
			'"' => return false,
			_ => {},
		}
	}
	true
}

fn string_literal(expr: &ast::Expr) -> Option<String> {
	let ast::Expr::Literal(literal) = expr else {
		return None;
	};
	matches!(literal.kind(), ast::LiteralKind::String(_))
		.then(|| literal.syntax().text().to_string())
}

fn sole_arg(list: ast::ArgList) -> Option<ast::Expr> {
	let mut args = list.args();
	let first = args.next()?;
	args.next().is_none().then_some(first)
}

/// The tail expression of a block that has no statements.
fn sole_tail(block: &ast::BlockExpr) -> Option<ast::Expr> {
	let list = block.stmt_list()?;
	if list.statements().next().is_some() {
		return None;
	}
	list.tail_expr()
}

#[cfg(test)]
mod tests {
	use std::path::Path;

	use super::*;
	use crate::lint::AnyLint;

	fn count(lint: &dyn AnyLint, source: &str) -> usize {
		let ctx = FileContext::new(Path::new("sample.rs"), source);
		let mut found = 0;
		lint.detect_erased(&ctx, &mut |_| found += 1);
		found
	}

	fn str_tables(source: &str) -> usize {
		count(&EnumStrTable, source)
	}

	fn display_tables(source: &str) -> usize {
		count(&EnumDisplayTable, source)
	}

	#[test]
	fn enum_to_string_tables_are_counted() {
		let source = r#"
			impl Kind {
				fn as_str(&self) -> &'static str {
					match self { Self::A => "a", Self::B(_) => "b", Kind::C { .. } => "c" }
				}
				fn name(&self) -> Str {
					match *self {
						Self::A | Self::B(_) => Str::from("ab"),
						Self::C => "c".into(),
						_ => "other".into(),
					}
				}
			}
		"#;
		assert_eq!(str_tables(source), 2);
		assert_eq!(display_tables(source), 0);
	}

	#[test]
	fn string_to_enum_tables_are_counted() {
		let source = r#"
			impl Kind {
				fn parse(s: &str) -> Option<Self> {
					match s { "a" => Some(Self::A), "b" | "bee" => Some(Self::B), _ => None }
				}
				fn from_name(s: &str) -> Result<Self, Bad> {
					match s { "a" => Ok(Kind::A), "b" => Ok(Kind::B(1)), _ => Err(Bad) }
				}
			}
		"#;
		assert_eq!(str_tables(source), 2);
	}

	#[test]
	fn display_tables_are_their_own_rule() {
		let source = r#"
			impl fmt::Display for Kind {
				fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
					match self { Self::A => f.write_str("a"), Self::B => write!(f, "b") }
				}
			}
		"#;
		assert_eq!(display_tables(source), 1);
		assert_eq!(str_tables(source), 0);
	}

	#[test]
	fn formatting_and_non_enum_matches_are_not_tables() {
		let source = r#"
			impl Kind {
				fn a(&self) -> String { match self { Self::A(n) => format!("a{n}"), Self::B => "b".into() } }
				fn b(&self) -> &'static str { match self { Self::A => "a" } }
				fn c(n: u32) -> &'static str { match n { 0 => "zero", 1 => "one", _ => "many" } }
				fn d(&self) -> &'static str { match self { Self::A if cfg => "a", Self::B => "b" } }
				fn e(&self) -> &'static str { match self { A => "a", B => "b" } }
				fn f(&self) -> u8 { match self { Self::A => 1, Self::B => 2 } }
				fn g(s: &str) -> u8 { match s { "a" => 1, "b" => 2, _ => 0 } }
			}
			impl fmt::Display for Kind {
				fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
					match self { Self::A(n) => write!(f, "a {n}"), Self::B => f.write_str("b") }
				}
			}
		"#;
		assert_eq!(str_tables(source), 0);
		assert_eq!(display_tables(source), 0);
	}

	#[test]
	fn glyph_and_sql_data_keyed_by_an_enum_is_allowed() {
		let source = r#"
			impl Kind {
				fn marker(&self) -> &'static str { match self { Self::A => "✓", Self::B => "x" } }
				fn code(&self) -> &'static str { match self { Self::A => "\u{f00c}", Self::B => "x" } }
				fn status_icon(&self) -> &'static str { match self { Self::A => "ok", Self::B => "bad" } }
				fn sql(&self) -> &'static str { match self { Self::A => "a", Self::B => "b" } }
				fn stmt(&self) -> &'static str {
					match self { Self::A => "SELECT 1", Self::B => "pragma journal_mode = wal" }
				}
				fn plain(&self) -> &'static str { match self { Self::A => "DELETE", Self::B => "GET" } }
			}
		"#;
		assert_eq!(str_tables(source), 1, "only `plain` is a table; the rest is keyed data");
	}

	#[test]
	fn test_code_and_allow_markers_do_not_count() {
		let source = r#"
			impl Kind {
				// lintx-allow: enum-str-table wire names are frozen by the protocol
				fn a(&self) -> &'static str { match self { Self::A => "a", Self::B => "b" } }
				fn b(&self) -> &'static str { match self { Self::A => "a", Self::B => "b" } }
			}
			#[cfg(test)]
			mod tests {
				fn c(k: Kind) -> &'static str { match k { Kind::A => "a", Kind::B => "b" } }
			}
			#[test]
			fn d() { let _ = match k { Kind::A => "a", Kind::B => "b" }; }
		"#;
		assert_eq!(str_tables(source), 1);
	}
}
