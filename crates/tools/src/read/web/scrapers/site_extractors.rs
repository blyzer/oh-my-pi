//! Deterministic per-site extractors for CISA KEV, pub.dev, Firefox add-ons and
//! the `JetBrains` Marketplace (ADR 0055, decision D3, slice S3), plus SEC
//! EDGAR and Semantic Scholar (slice S4).
//!
//! Each extractor derives its API endpoint from the authored URL and renders
//! the response. No model is involved. A recognized URL that yields no entry
//! (no CVE id, a failed request, an unparsable body, an absent CVE) returns
//! Ok(None). The caller then runs the generic fetch pipeline and never
//! the catalog, because the catalog answers these hosts with the wrong content.
//! The registry enables this module only while `sv_read_site_extractors` is on.

use std::fmt::Write as _;

use futures::join;
use omp_core::USER_AGENT;
use serde_json::Value;
use url::Url;

use super::utils::{
	encode_uri_component, format_number, html_to_basic_markdown, percent_decode_component,
};
use crate::read::web::types::{HttpClient, HttpRequest, RenderResult, WebError};

const KEV_FEED_URL: &str =
	"https://www.cisa.gov/sites/default/files/feeds/known_exploited_vulnerabilities.json";
const MAX_DEPENDENCIES: usize = 20;
const MAX_PERMISSIONS: usize = 40;
/// A README shorter than this is a stub or page chrome, not worth a section.
const README_MIN_CHARS: usize = 100;
/// Filings listed for a company. The submissions feed carries about a thousand.
const MAX_FILINGS: usize = 20;
/// Fields requested from the Semantic Scholar graph API.
const SCHOLAR_FIELDS: &str = "title,abstract,authors,year,venue,publicationDate,citationCount,\
                              referenceCount,influentialCitationCount,fieldsOfStudy,tldr,\
                              externalIds,openAccessPdf";

/// A site this module renders itself. Recognition is by host and path only;
/// whether the URL names an entry is decided afterwards by identify.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Site {
	CisaKev,
	PubDev,
	FirefoxAddon,
	JetBrains,
	SecEdgar,
	SemanticScholar,
}

/// Returns whether this module owns the URL, whether or not it can extract an
/// entry from it.
pub(super) fn recognizes(url: &Url) -> bool {
	recognize(url).is_some()
}

/// Renders a URL this module owns. Returns Ok(None) when the URL names no entry
/// or the entry cannot be fetched or parsed.
pub(super) async fn render<C: HttpClient + Sync>(
	client: &C,
	url: &Url,
) -> Result<Option<RenderResult>, WebError> {
	let Some(site) = recognize(url) else {
		return Ok(None);
	};
	let Some(id) = identify(site, url) else {
		return Ok(None);
	};
	match site {
		Site::CisaKev => cisa_kev(client, url, &id).await,
		Site::PubDev => pub_dev(client, url, &id).await,
		Site::FirefoxAddon => firefox_addon(client, url, &id).await,
		Site::JetBrains => jetbrains(client, url, &id).await,
		Site::SecEdgar => sec_edgar(client, url, &id).await,
		Site::SemanticScholar => semantic_scholar(client, url, &id).await,
	}
}

fn recognize(url: &Url) -> Option<Site> {
	let host = url.host_str()?.to_ascii_lowercase();
	let host = host.trim_start_matches("www.");
	match host {
		"pub.dev" => Some(Site::PubDev),
		"addons.mozilla.org" => Some(Site::FirefoxAddon),
		"plugins.jetbrains.com" => Some(Site::JetBrains),
		_ if host == "sec.gov" || host.ends_with(".sec.gov") => Some(Site::SecEdgar),
		"semanticscholar.org" | "api.semanticscholar.org" => Some(Site::SemanticScholar),
		_ if host.ends_with("cisa.gov")
			&& url
				.path()
				.to_ascii_lowercase()
				.contains("known-exploited-vulnerabilities") =>
		{
			Some(Site::CisaKev)
		},
		_ => None,
	}
}

/// The entry a recognized URL names: a CVE id, a package name, an add-on slug
/// or a plugin id.
fn identify(site: Site, url: &Url) -> Option<String> {
	if site == Site::CisaKev {
		return find_cve_id(url.path()).or_else(|| find_cve_id(url.query().unwrap_or("")));
	}
	if site == Site::SecEdgar {
		return edgar_cik(url);
	}
	let mut parts = url.path_segments()?.filter(|part| !part.is_empty());
	match site {
		Site::PubDev => {
			if parts.next()? != "packages" {
				return None;
			}
			percent_decode_component(parts.next()?)
		},
		Site::FirefoxAddon => {
			parts.find(|part| *part == "addon")?;
			percent_decode_component(parts.next()?)
		},
		Site::JetBrains => {
			if parts.next()? != "plugin" {
				return None;
			}
			let segment = parts.next()?;
			let digits = segment.bytes().take_while(u8::is_ascii_digit).count();
			let (plugin_id, rest) = segment.split_at(digits);
			(!plugin_id.is_empty() && (rest.is_empty() || rest.starts_with('-')))
				.then(|| plugin_id.to_owned())
		},
		Site::SemanticScholar => {
			parts.find(|part| *part == "paper")?;
			parts
				.find(|part| is_paper_id(part))
				.map(str::to_ascii_lowercase)
		},
		Site::CisaKev | Site::SecEdgar => None,
	}
}

/// Returns the first CVE-YYYY-NNNN(NNN) id in the text, upper-cased.
fn find_cve_id(text: &str) -> Option<String> {
	let bytes = text.as_bytes();
	let mut start = 0;
	while start + 4 <= bytes.len() {
		if !bytes[start..start + 4].eq_ignore_ascii_case(b"CVE-") {
			start += 1;
			continue;
		}
		let rest = &bytes[start + 4..];
		if rest.len() > 4 && rest[..4].iter().all(u8::is_ascii_digit) && rest[4] == b'-' {
			let serial = rest[5..]
				.iter()
				.take(7)
				.take_while(|byte| byte.is_ascii_digit())
				.count();
			if serial >= 4 {
				return Some(text[start..start + 9 + serial].to_ascii_uppercase());
			}
		}
		start += 1;
	}
	None
}

fn json_request(url: &str) -> HttpRequest {
	HttpRequest::new(url)
		.with_header("User-Agent", USER_AGENT)
		.with_header("Accept", "application/json")
}

/// One GET whose body is a JSON document. Any failure is a decline, not an
/// error.
async fn get_json<C: HttpClient + Sync>(client: &C, url: &str) -> Option<Value> {
	let response = client.get(json_request(url)).await.ok()?;
	if !response.is_success() {
		return None;
	}
	serde_json::from_slice(&response.body).ok()
}

/// A non-blank string field.
fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
	value
		.get(key)
		.and_then(Value::as_str)
		.map(str::trim)
		.filter(|text| !text.is_empty())
}

/// Converts an HTML fragment to basic markdown; blank output is a decline.
fn html_text(html: &str) -> Option<String> {
	let markdown = html_to_basic_markdown(html).ok()?;
	let markdown = markdown.as_str().trim();
	(!markdown.is_empty()).then(|| markdown.to_owned())
}

async fn cisa_kev<C: HttpClient + Sync>(
	client: &C,
	url: &Url,
	cve: &str,
) -> Result<Option<RenderResult>, WebError> {
	let Some(feed) = get_json(client, KEV_FEED_URL).await else {
		return Ok(None);
	};
	let Some(entry) = feed
		.get("vulnerabilities")
		.and_then(Value::as_array)
		.and_then(|entries| {
			entries
				.iter()
				.find(|entry| text(entry, "cveID").is_some_and(|id| id.eq_ignore_ascii_case(cve)))
		})
	else {
		return Ok(None);
	};

	let mut markdown = format!("# {cve}\n\n");
	if let Some(name) = text(entry, "vulnerabilityName") {
		write!(markdown, "{name}\n\n").expect("writing to String cannot fail");
	}
	markdown.push_str("## Metadata\n\n");
	for (label, key) in [
		("Vendor", "vendorProject"),
		("Product", "product"),
		("Date Added", "dateAdded"),
		("Due Date", "dueDate"),
		("Known Ransomware Campaign Use", "knownRansomwareCampaignUse"),
	] {
		if let Some(value) = text(entry, key) {
			writeln!(markdown, "**{label}:** {value}").expect("writing to String cannot fail");
		}
	}
	let cwes: Vec<&str> = entry
		.get("cwes")
		.and_then(Value::as_array)
		.map(|cwes| cwes.iter().filter_map(Value::as_str).collect())
		.unwrap_or_default();
	if !cwes.is_empty() {
		writeln!(markdown, "**CWEs:** {}", cwes.join(", ")).expect("writing to String cannot fail");
	}
	markdown.push('\n');
	for (heading, key) in [
		("Description", "shortDescription"),
		("Required Action", "requiredAction"),
		("Notes", "notes"),
	] {
		if let Some(value) = text(entry, key) {
			write!(markdown, "## {heading}\n\n{value}\n\n").expect("writing to String cannot fail");
		}
	}
	writeln!(markdown, "**Source:** {url}").expect("writing to String cannot fail");
	Ok(Some(RenderResult::markdown(&markdown, "cisa-kev")))
}

async fn pub_dev<C: HttpClient + Sync>(
	client: &C,
	url: &Url,
	package: &str,
) -> Result<Option<RenderResult>, WebError> {
	let encoded = encode_uri_component(package);
	let api = format!("https://pub.dev/api/packages/{encoded}");
	let Some(data) = get_json(client, &api).await else {
		return Ok(None);
	};
	let Some(latest) = data.get("latest") else {
		return Ok(None);
	};
	let Some(version) = text(latest, "version") else {
		return Ok(None);
	};
	let no_pubspec = Value::Null;
	let pubspec = latest.get("pubspec").unwrap_or(&no_pubspec);
	let name = text(&data, "name").unwrap_or(package);

	let mut markdown = format!("# {name}\n\n");
	if let Some(description) = text(pubspec, "description") {
		write!(markdown, "{description}\n\n").expect("writing to String cannot fail");
	}
	write!(markdown, "**Latest:** {version}").expect("writing to String cannot fail");
	if let Some(published) = text(latest, "published") {
		let date = published.get(..10).unwrap_or(published);
		write!(markdown, " · **Published:** {date}").expect("writing to String cannot fail");
	}
	markdown.push('\n');
	for (label, key) in
		[("Homepage", "homepage"), ("Repository", "repository"), ("Documentation", "documentation")]
	{
		if let Some(value) = text(pubspec, key) {
			writeln!(markdown, "**{label}:** {value}").expect("writing to String cannot fail");
		}
	}
	if let Some(environment) = pubspec.get("environment").and_then(Value::as_object) {
		let constraints: Vec<String> = environment
			.iter()
			.filter_map(|(key, value)| Some(format!("{key}: {}", value.as_str()?)))
			.collect();
		if !constraints.is_empty() {
			writeln!(markdown, "**SDK:** {}", constraints.join(", "))
				.expect("writing to String cannot fail");
		}
	}
	if let Some(topics) = pubspec.get("topics").and_then(Value::as_array) {
		let topics: Vec<&str> = topics.iter().filter_map(Value::as_str).collect();
		if !topics.is_empty() {
			writeln!(markdown, "**Topics:** {}", topics.join(", "))
				.expect("writing to String cannot fail");
		}
	}
	if let Some(dependencies) = pubspec
		.get("dependencies")
		.and_then(Value::as_object)
		.filter(|dependencies| !dependencies.is_empty())
	{
		write!(markdown, "\n## Dependencies ({})\n\n", dependencies.len())
			.expect("writing to String cannot fail");
		for (dependency, constraint) in dependencies.iter().take(MAX_DEPENDENCIES) {
			let line = match constraint {
				Value::String(constraint) => format!("- {dependency}: {constraint}\n"),
				Value::Object(_) => format!("- {dependency}: complex\n"),
				_ => format!("- {dependency}\n"),
			};
			markdown.push_str(&line);
		}
		if dependencies.len() > MAX_DEPENDENCIES {
			write!(markdown, "\n[…{} dependencies elided…]\n", dependencies.len() - MAX_DEPENDENCIES)
				.expect("writing to String cannot fail");
		}
	}

	// The JSON API carries no README; the package page does.
	if let Some(readme) = pub_dev_readme(client, &encoded).await {
		write!(markdown, "\n## README\n\n{readme}\n").expect("writing to String cannot fail");
	}
	writeln!(markdown, "\n**Source:** {url}").expect("writing to String cannot fail");
	Ok(Some(RenderResult::markdown(&markdown, "pub.dev")))
}

/// The README section of the package page, or None when the page cannot be
/// fetched or has none.
async fn pub_dev_readme<C: HttpClient + Sync>(client: &C, encoded_package: &str) -> Option<String> {
	let page_url = format!("https://pub.dev/packages/{encoded_package}");
	let response = client
		.get(
			HttpRequest::new(page_url)
				.with_header("User-Agent", USER_AGENT)
				.with_header("Accept", "text/html"),
		)
		.await
		.ok()?;
	if !response.is_success() {
		return None;
	}
	let page = std::str::from_utf8(&response.body).ok()?;
	let marker = page.find("markdown-body")?;
	let open = page[..marker].rfind("<section")?;
	let body_start = open + page[open..].find('>')? + 1;
	let body_end = body_start + page[body_start..].find("</section>")?;
	html_text(&page[body_start..body_end]).filter(|readme| readme.chars().count() > README_MIN_CHARS)
}

/// Picks one locale from a Firefox add-ons field, which is a plain string or a
/// locale map.
fn localized(value: Option<&Value>, default_locale: &str) -> Option<String> {
	let picked = match value? {
		Value::String(text) => text.as_str(),
		Value::Object(map) => map
			.get(default_locale)
			.and_then(Value::as_str)
			.filter(|text| !text.trim().is_empty())
			.or_else(|| {
				map.values()
					.filter_map(Value::as_str)
					.find(|text| !text.trim().is_empty())
			})?,
		_ => return None,
	};
	let picked = picked.trim();
	(!picked.is_empty()).then(|| picked.to_owned())
}

async fn firefox_addon<C: HttpClient + Sync>(
	client: &C,
	url: &Url,
	slug: &str,
) -> Result<Option<RenderResult>, WebError> {
	let encoded = encode_uri_component(slug);
	let api = format!("https://addons.mozilla.org/api/v5/addons/addon/{encoded}/");
	let Some(data) = get_json(client, &api).await else {
		return Ok(None);
	};
	let locale = text(&data, "default_locale").unwrap_or("en-US");
	let name = localized(data.get("name"), locale).unwrap_or_else(|| slug.to_owned());

	let mut markdown = format!("# {name}\n\n");
	if let Some(summary) = localized(data.get("summary"), locale) {
		write!(markdown, "{summary}\n\n").expect("writing to String cannot fail");
	}
	let authors: Vec<&str> = data
		.get("authors")
		.and_then(Value::as_array)
		.map(|authors| {
			authors
				.iter()
				.filter_map(|author| text(author, "name"))
				.collect()
		})
		.unwrap_or_default();
	if !authors.is_empty() {
		let plural = if authors.len() > 1 { "s" } else { "" };
		writeln!(markdown, "**Author{plural}:** {}", authors.join(", "))
			.expect("writing to String cannot fail");
	}
	if let Some(ratings) = data.get("ratings")
		&& let Some(average) = ratings.get("average").and_then(Value::as_f64)
	{
		write!(markdown, "**Rating:** {average:.2}").expect("writing to String cannot fail");
		if let Some(count) = ratings.get("count").and_then(Value::as_u64) {
			write!(markdown, " ({} reviews)", format_number(count))
				.expect("writing to String cannot fail");
		}
		markdown.push('\n');
	}
	if let Some(users) = data
		.get("average_daily_users")
		.and_then(Value::as_u64)
		.or_else(|| data.get("weekly_downloads").and_then(Value::as_u64))
	{
		writeln!(markdown, "**Users:** {}", format_number(users))
			.expect("writing to String cannot fail");
	}
	let current = data.get("current_version");
	if let Some(version) = current.and_then(|current| text(current, "version")) {
		writeln!(markdown, "**Version:** {version}").expect("writing to String cannot fail");
	}
	let categories: Vec<&str> = data
		.get("categories")
		.and_then(Value::as_array)
		.map(|categories| categories.iter().filter_map(Value::as_str).collect())
		.unwrap_or_default();
	if !categories.is_empty() {
		writeln!(markdown, "**Categories:** {}", categories.join(", "))
			.expect("writing to String cannot fail");
	}
	if let Some(license) = current.and_then(|current| current.get("license")) {
		let license_name = localized(license.get("name"), locale)
			.or_else(|| text(license, "slug").map(str::to_owned));
		let line = match (license_name, text(license, "url")) {
			(Some(name), Some(license_url)) => Some(format!("**License:** [{name}]({license_url})\n")),
			(Some(name), None) => Some(format!("**License:** {name}\n")),
			(None, Some(license_url)) => Some(format!("**License:** {license_url}\n")),
			(None, None) => None,
		};
		if let Some(line) = line {
			markdown.push_str(&line);
		}
	}
	let homepage = data.get("homepage");
	if let Some(homepage) = localized(homepage.and_then(|home| home.get("url")), locale)
		.or_else(|| localized(homepage.and_then(|home| home.get("outgoing")), locale))
	{
		writeln!(markdown, "**Homepage:** {homepage}").expect("writing to String cannot fail");
	}
	if let Some(description) =
		localized(data.get("description"), locale).and_then(|html| html_text(&html))
	{
		write!(markdown, "\n## Description\n\n{description}\n")
			.expect("writing to String cannot fail");
	}
	let permissions = permissions(current.and_then(|current| current.get("file")));
	if !permissions.is_empty() {
		write!(markdown, "\n## Permissions ({})\n\n", permissions.len())
			.expect("writing to String cannot fail");
		for permission in permissions.iter().take(MAX_PERMISSIONS) {
			writeln!(markdown, "- {permission}").expect("writing to String cannot fail");
		}
		if permissions.len() > MAX_PERMISSIONS {
			write!(markdown, "\n[…{} permissions elided…]\n", permissions.len() - MAX_PERMISSIONS)
				.expect("writing to String cannot fail");
		}
	}
	writeln!(markdown, "\n**Source:** {url}").expect("writing to String cannot fail");
	Ok(Some(RenderResult::markdown(&markdown, "firefox-addons")))
}

/// Distinct permissions from the four manifest lists, in declaration order.
fn permissions(file: Option<&Value>) -> Vec<&str> {
	let mut permissions: Vec<&str> = Vec::new();
	let Some(file) = file else {
		return permissions;
	};
	for key in
		["permissions", "host_permissions", "optional_permissions", "optional_host_permissions"]
	{
		for item in file
			.get(key)
			.and_then(Value::as_array)
			.into_iter()
			.flatten()
			.filter_map(Value::as_str)
		{
			if !item.is_empty() && !permissions.contains(&item) {
				permissions.push(item);
			}
		}
	}
	permissions
}

async fn jetbrains<C: HttpClient + Sync>(
	client: &C,
	url: &Url,
	plugin_id: &str,
) -> Result<Option<RenderResult>, WebError> {
	let plugin_url = format!("https://plugins.jetbrains.com/api/plugins/{plugin_id}");
	let updates_url = format!("{plugin_url}/updates?size=1");
	let (plugin, updates) = join!(get_json(client, &plugin_url), get_json(client, &updates_url));
	let (Some(plugin), Some(updates)) = (plugin, updates) else {
		return Ok(None);
	};
	let Some(name) = text(&plugin, "name") else {
		return Ok(None);
	};
	let Some(updates) = updates.as_array() else {
		return Ok(None);
	};

	let mut markdown = format!("# {name}\n\n");
	if let Some(description) = text(&plugin, "description")
		.or_else(|| text(&plugin, "preview"))
		.and_then(html_text)
	{
		write!(markdown, "{description}\n\n").expect("writing to String cannot fail");
	}
	writeln!(markdown, "**Plugin ID:** {plugin_id}").expect("writing to String cannot fail");
	if let Some(vendor) = plugin
		.get("vendor")
		.and_then(|vendor| text(vendor, "name").or_else(|| text(vendor, "publicName")))
	{
		writeln!(markdown, "**Vendor:** {vendor}").expect("writing to String cannot fail");
	}
	if let Some(downloads) = plugin.get("downloads").and_then(Value::as_u64) {
		writeln!(markdown, "**Downloads:** {}", format_number(downloads))
			.expect("writing to String cannot fail");
	}
	let (rating, votes) = plugin_rating(&plugin);
	if let Some(rating) = rating {
		write!(markdown, "**Rating:** {rating:.2}").expect("writing to String cannot fail");
		if let Some(votes) = votes {
			write!(markdown, " ({} votes)", format_number(votes))
				.expect("writing to String cannot fail");
		}
		markdown.push('\n');
	}
	let tags: Vec<&str> = plugin
		.get("tags")
		.and_then(Value::as_array)
		.map(|tags| tags.iter().filter_map(|tag| text(tag, "name")).collect())
		.unwrap_or_default();
	if !tags.is_empty() {
		writeln!(markdown, "**Tags:** {}", tags.join(", ")).expect("writing to String cannot fail");
	}

	if let Some(update) = updates.first() {
		markdown.push_str("\n## Latest Release\n\n");
		if let Some(version) = text(update, "version") {
			writeln!(markdown, "**Version:** {version}").expect("writing to String cannot fail");
		}
		if let Some(channel) = text(update, "channel") {
			writeln!(markdown, "**Channel:** {channel}").expect("writing to String cannot fail");
		}
		let build = text(update, "sinceUntil").map(str::to_owned).or_else(|| {
			match (text(update, "since"), text(update, "until")) {
				(Some(since), Some(until)) => Some(format!("{since} - {until}")),
				(Some(since), None) => Some(format!("{since}+")),
				_ => None,
			}
		});
		if let Some(build) = build {
			writeln!(markdown, "**Build Compatibility:** {build}")
				.expect("writing to String cannot fail");
		}
		if let Some(downloads) = update.get("downloads").and_then(Value::as_u64) {
			writeln!(markdown, "**Release Downloads:** {}", format_number(downloads))
				.expect("writing to String cannot fail");
		}
		if let Some(compatible) = update
			.get("compatibleVersions")
			.and_then(Value::as_object)
			.filter(|compatible| !compatible.is_empty())
		{
			let mut products: Vec<(&String, &str)> = compatible
				.iter()
				.filter_map(|(product, version)| Some((product, version.as_str()?)))
				.collect();
			products.sort_unstable_by(|a, b| a.0.cmp(b.0));
			markdown.push_str("\n## IDE Compatibility\n\n");
			for (product, version) in products {
				writeln!(markdown, "- {product}: {version}").expect("writing to String cannot fail");
			}
		}
	}
	writeln!(markdown, "\n**Source:** {url}").expect("writing to String cannot fail");
	Ok(Some(RenderResult::markdown(&markdown, "jetbrains-marketplace")))
}

/// The plugin rating and vote count. The API sends either a bare number or an
/// object.
fn plugin_rating(plugin: &Value) -> (Option<f64>, Option<u64>) {
	let count = plugin.get("ratingCount").and_then(Value::as_u64);
	match plugin.get("rating") {
		Some(Value::Number(number)) => (number.as_f64(), count),
		Some(rating) if rating.is_object() => (
			["rating", "value", "score"]
				.iter()
				.find_map(|key| rating.get(*key).and_then(Value::as_f64)),
			["votes", "totalVotes", "count"]
				.iter()
				.find_map(|key| rating.get(*key).and_then(Value::as_u64))
				.or(count),
		),
		_ => (None, count),
	}
}

/// The ten-digit zero-padded CIK an EDGAR URL names. The recognized shapes are
/// the company browse page (the CIK query parameter), /cik/<n>,
/// /submissions/CIK<n>.json and /Archives/edgar/data/<n>/. A ticker or a
/// company name in the query is not a CIK and names no entry.
fn edgar_cik(url: &Url) -> Option<String> {
	let mut parts = url.path_segments()?.filter(|part| !part.is_empty());
	let first = parts.next()?;
	let raw = if first.eq_ignore_ascii_case("cgi-bin") {
		if !parts.next()?.eq_ignore_ascii_case("browse-edgar") {
			return None;
		}
		url.query_pairs()
			.find(|(key, _)| key.eq_ignore_ascii_case("CIK"))?
			.1
			.into_owned()
	} else if first.eq_ignore_ascii_case("cik") {
		parts.next()?.to_owned()
	} else if first.eq_ignore_ascii_case("submissions") {
		let file = parts.next()?.to_ascii_lowercase();
		file.strip_prefix("cik")?.strip_suffix(".json")?.to_owned()
	} else if first.eq_ignore_ascii_case("archives") {
		if !parts.next()?.eq_ignore_ascii_case("edgar") || !parts.next()?.eq_ignore_ascii_case("data")
		{
			return None;
		}
		parts.next()?.to_owned()
	} else {
		return None;
	};
	normalize_cik(&raw)
}

/// Zero-pads one to ten digits to the ten-digit form the submissions API takes.
/// Zero, a longer number and anything that is not all digits are not a CIK.
fn normalize_cik(raw: &str) -> Option<String> {
	let raw = raw.trim();
	if raw.is_empty() || raw.len() > 10 || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
		return None;
	}
	let number: u64 = raw.parse().ok()?;
	(number != 0).then(|| format!("{number:010}"))
}

/// A column of a table the SEC publishes as parallel arrays. A missing or
/// non-string cell reads as blank so the columns stay aligned by index.
fn string_column<'a>(value: &'a Value, key: &str) -> Vec<&'a str> {
	value
		.get(key)
		.and_then(Value::as_array)
		.map(|cells| {
			cells
				.iter()
				.map(|cell| cell.as_str().unwrap_or("").trim())
				.collect()
		})
		.unwrap_or_default()
}

async fn sec_edgar<C: HttpClient + Sync>(
	client: &C,
	url: &Url,
	cik: &str,
) -> Result<Option<RenderResult>, WebError> {
	let api = format!("https://data.sec.gov/submissions/CIK{cik}.json");
	let Some(company) = get_json(client, &api).await else {
		return Ok(None);
	};
	let Some(name) = text(&company, "name") else {
		return Ok(None);
	};

	let mut markdown = format!("# {name}\n\n**CIK:** {cik}\n");
	for (label, key) in [
		("Entity Type", "entityType"),
		("State of Incorporation", "stateOfIncorporation"),
		("Fiscal Year End", "fiscalYearEnd"),
	] {
		if let Some(value) = text(&company, key) {
			writeln!(markdown, "**{label}:** {value}").expect("writing to String cannot fail");
		}
	}
	let sic = match (text(&company, "sic"), text(&company, "sicDescription")) {
		(Some(code), Some(description)) => Some(format!("{code} {description}")),
		(Some(only), None) | (None, Some(only)) => Some(only.to_owned()),
		(None, None) => None,
	};
	if let Some(sic) = sic {
		writeln!(markdown, "**SIC:** {sic}").expect("writing to String cannot fail");
	}
	let tickers = string_column(&company, "tickers");
	let exchanges = string_column(&company, "exchanges");
	let listed: Vec<String> = tickers
		.iter()
		.enumerate()
		.filter(|(_, ticker)| !ticker.is_empty())
		.map(|(index, ticker)| match exchanges.get(index).filter(|exchange| !exchange.is_empty()) {
			Some(exchange) => format!("{ticker} ({exchange})"),
			None => (*ticker).to_owned(),
		})
		.collect();
	if !listed.is_empty() {
		writeln!(markdown, "**Tickers:** {}", listed.join(", "))
			.expect("writing to String cannot fail");
	}
	let former: Vec<&str> = company
		.get("formerNames")
		.and_then(Value::as_array)
		.map(|names| {
			names
				.iter()
				.filter_map(|entry| text(entry, "name"))
				.collect()
		})
		.unwrap_or_default();
	if !former.is_empty() {
		writeln!(markdown, "**Former Names:** {}", former.join(", "))
			.expect("writing to String cannot fail");
	}

	if let Some(recent) = company
		.get("filings")
		.and_then(|filings| filings.get("recent"))
	{
		let forms = string_column(recent, "form");
		if !forms.is_empty() {
			let dates = string_column(recent, "filingDate");
			let reports = string_column(recent, "reportDate");
			let accessions = string_column(recent, "accessionNumber");
			let documents = string_column(recent, "primaryDocument");
			let descriptions = string_column(recent, "primaryDocDescription");
			let cell = |column: &[&str], index: usize| {
				column.get(index).copied().unwrap_or("").replace('|', "/")
			};
			let archive_root =
				format!("https://www.sec.gov/Archives/edgar/data/{}", cik.trim_start_matches('0'));
			markdown.push_str(
				"\n## Recent Filings\n\n| Form | Filed | Report Date | Description | Document \
				 |\n|---|---|---|---|---|\n",
			);
			for (index, form) in forms.iter().enumerate().take(MAX_FILINGS) {
				let document = documents.get(index).copied().unwrap_or("");
				let accession = accessions.get(index).copied().unwrap_or("");
				let link = if document.is_empty() || accession.is_empty() {
					cell(&documents, index)
				} else {
					format!("[{document}]({archive_root}/{}/{document})", accession.replace('-', ""))
				};
				writeln!(
					markdown,
					"| {} | {} | {} | {} | {link} |",
					form.replace('|', "/"),
					cell(&dates, index),
					cell(&reports, index),
					cell(&descriptions, index),
				)
				.expect("writing to String cannot fail");
			}
			if forms.len() > MAX_FILINGS {
				write!(markdown, "\n{} more recent filings omitted.\n", forms.len() - MAX_FILINGS)
					.expect("writing to String cannot fail");
			}
		}
	}
	write!(markdown, "\n**Source:** {url}\n").expect("writing to String cannot fail");
	Ok(Some(RenderResult::markdown(&markdown, "sec-edgar")))
}

/// A Semantic Scholar paper id: 40 hexadecimal digits.
fn is_paper_id(segment: &str) -> bool {
	segment.len() == 40 && segment.bytes().all(|byte| byte.is_ascii_hexdigit())
}

async fn semantic_scholar<C: HttpClient + Sync>(
	client: &C,
	url: &Url,
	paper_id: &str,
) -> Result<Option<RenderResult>, WebError> {
	let api =
		format!("https://api.semanticscholar.org/graph/v1/paper/{paper_id}?fields={SCHOLAR_FIELDS}");
	let Some(paper) = get_json(client, &api).await else {
		return Ok(None);
	};
	let Some(title) = text(&paper, "title") else {
		return Ok(None);
	};

	let mut markdown = format!("# {title}\n\n");
	let authors: Vec<&str> = paper
		.get("authors")
		.and_then(Value::as_array)
		.map(|authors| {
			authors
				.iter()
				.filter_map(|author| text(author, "name"))
				.collect()
		})
		.unwrap_or_default();
	if !authors.is_empty() {
		writeln!(markdown, "**Authors:** {}", authors.join(", "))
			.expect("writing to String cannot fail");
	}
	if let Some(venue) = text(&paper, "venue") {
		writeln!(markdown, "**Venue:** {venue}").expect("writing to String cannot fail");
	}
	if let Some(year) = paper.get("year").and_then(Value::as_u64) {
		writeln!(markdown, "**Year:** {year}").expect("writing to String cannot fail");
	}
	if let Some(published) = text(&paper, "publicationDate") {
		writeln!(markdown, "**Published:** {published}").expect("writing to String cannot fail");
	}
	let counts: Vec<String> = [
		("Citations", "citationCount"),
		("Influential Citations", "influentialCitationCount"),
		("References", "referenceCount"),
	]
	.into_iter()
	.filter_map(|(label, key)| {
		let count = paper.get(key).and_then(Value::as_u64)?;
		Some(format!("**{label}:** {}", format_number(count)))
	})
	.collect();
	if !counts.is_empty() {
		writeln!(markdown, "{}", counts.join(" · ")).expect("writing to String cannot fail");
	}
	let fields: Vec<&str> = paper
		.get("fieldsOfStudy")
		.and_then(Value::as_array)
		.map(|fields| fields.iter().filter_map(Value::as_str).collect())
		.unwrap_or_default();
	if !fields.is_empty() {
		writeln!(markdown, "**Fields:** {}", fields.join(", "))
			.expect("writing to String cannot fail");
	}
	markdown.push('\n');

	if let Some(tldr) = paper.get("tldr").and_then(|tldr| text(tldr, "text")) {
		write!(markdown, "## TLDR\n\n{tldr}\n\n").expect("writing to String cannot fail");
	}
	if let Some(summary) = text(&paper, "abstract") {
		write!(markdown, "## Abstract\n\n{summary}\n\n").expect("writing to String cannot fail");
	}
	let identifiers: Vec<String> = paper
		.get("externalIds")
		.and_then(Value::as_object)
		.map(|ids| {
			ids.iter()
				.filter_map(|(key, value)| match value {
					Value::String(id) if !id.trim().is_empty() => {
						Some(format!("- **{key}:** {}", id.trim()))
					},
					Value::Number(id) => Some(format!("- **{key}:** {id}")),
					_ => None,
				})
				.collect()
		})
		.unwrap_or_default();
	if !identifiers.is_empty() {
		write!(markdown, "## Identifiers\n\n{}\n\n", identifiers.join("\n"))
			.expect("writing to String cannot fail");
	}
	if let Some(pdf) = paper.get("openAccessPdf").and_then(|pdf| text(pdf, "url")) {
		writeln!(markdown, "**Open-access PDF:** {pdf}").expect("writing to String cannot fail");
	}
	writeln!(markdown, "**Source:** {url}").expect("writing to String cannot fail");
	Ok(Some(RenderResult::markdown(&markdown, "semantic-scholar")))
}

#[cfg(test)]
mod tests {
	use std::{
		collections::VecDeque,
		future::{Future, ready},
	};

	use bytes::Bytes;
	use parking_lot::Mutex;
	use smallvec::SmallVec;

	use super::*;
	use crate::read::web::{scrapers, types::HttpResponse};

	const KEV_FEED: &str = r#"{
  "title": "CISA Catalog of Known Exploited Vulnerabilities",
  "vulnerabilities": [
    {"cveID": "CVE-2021-44228", "vendorProject": "Apache", "product": "Log4j2",
     "vulnerabilityName": "Apache Log4j2 Remote Code Execution Vulnerability",
     "dateAdded": "2021-12-10", "shortDescription": "Log4j2 JNDI RCE.",
     "requiredAction": "Apply updates.", "dueDate": "2021-12-24",
     "knownRansomwareCampaignUse": "Known", "cwes": ["CWE-20", "CWE-400"]},
    {"cveID": "CVE-2021-45046", "vendorProject": "Apache", "product": "Log4j2",
     "vulnerabilityName": "Apache Log4j2 Incomplete Fix", "dateAdded": "2021-12-14"}
  ]
}"#;

	const PUB_API: &str = r#"{
  "name": "http",
  "latest": {
    "version": "1.2.2",
    "published": "2024-05-01T10:00:00Z",
    "pubspec": {
      "description": "A composable HTTP client.",
      "homepage": "https://example.dev/http",
      "environment": {"sdk": "^3.4.0"},
      "dependencies": {"async": "^2.11.0", "meta": "^1.9.0"}
    }
  }
}"#;

	const PUB_PAGE: &str = r#"<html><body><div class="sidebar">side</div>
<section class="tab-content detail-tab-readme-content -active markdown-body">
<p>The http package provides a composable, multi-platform, Future-based API for making
HTTP requests. It works on the server and in the browser, and it is designed so that
clients can be composed from small pieces without losing type safety.</p>
</section></body></html>"#;

	const ADDON: &str = r#"{
  "name": {"en-US": "uBlock Origin"},
  "summary": {"en-US": "Finally, an efficient blocker."},
  "description": {"en-US": "<p>Blocks ads and trackers.</p>"},
  "default_locale": "en-US",
  "authors": [{"name": "Raymond Hill"}],
  "ratings": {"average": 4.8, "count": 22362},
  "average_daily_users": 1000000,
  "categories": ["privacy-security"],
  "homepage": {"url": {"en-US": "https://github.com/gorhill/uBlock"}},
  "current_version": {
    "version": "1.66.4",
    "license": {"name": {"en-US": "GPL-3.0"}, "slug": "GPL-3.0"},
    "file": {
      "permissions": ["tabs", "<all_urls>"],
      "host_permissions": ["<all_urls>"]
    }
  }
}"#;

	const EDGAR_SUBMISSIONS: &str = r#"{
  "cik": "320193",
  "name": "Apple Inc.",
  "entityType": "operating",
  "sic": "3571",
  "sicDescription": "Electronic Computers",
  "stateOfIncorporation": "CA",
  "fiscalYearEnd": "0926",
  "tickers": ["AAPL", "AAPL-PQ"],
  "exchanges": ["Nasdaq", ""],
  "formerNames": [{"name": "Apple Computer, Inc."}],
  "filings": {
	"recent": {
	  "form": ["10-K", "8-K", "10-Q"],
	  "filingDate": ["2024-11-01", "2024-10-31", "2024-08-02"],
	  "reportDate": ["2024-09-28", "", "2024-06-29"],
	  "accessionNumber": ["0000320193-24-000123", "0000320193-24-000120", "0000320193-24-000100"],
	  "primaryDocument": ["aapl-20240928.htm", "a8k.htm", "aapl-20240629.htm"],
	  "primaryDocDescription": ["10-K", "8-K | Results", "10-Q"]
	}
  }
}"#;

	const SCHOLAR_PAPER: &str = r#"{
  "paperId": "204e3073870fae3d05bcbc2f6a8e263d9b72e776",
  "title": "Attention is All you Need",
  "abstract": "The dominant sequence transduction models are based on complex recurrent networks.",
  "authors": [{"authorId": "1", "name": "Ashish Vaswani"}, {"authorId": "2", "name": "Noam Shazeer"}],
  "venue": "Neural Information Processing Systems",
  "year": 2017,
  "publicationDate": "2017-12-06",
  "citationCount": 150000,
  "influentialCitationCount": 9000,
  "referenceCount": 41,
  "fieldsOfStudy": ["Computer Science"],
  "tldr": {"model": "tldr@v2.0.0", "text": "A new network architecture based only on attention."},
  "externalIds": {"ArXiv": "1706.03762", "DOI": "10.48550/arXiv.1706.03762", "CorpusId": 13756489},
  "openAccessPdf": {"url": "https://arxiv.org/pdf/1706.03762", "status": "GREEN"}
}"#;

	const PLUGIN: &str = r#"{
  "id": 7322,
  "name": "Python Community Edition",
  "description": "<p>Python support for IntelliJ IDEA.</p>",
  "vendor": {"name": "JetBrains s.r.o."},
  "rating": {"rating": 4.5, "votes": 120},
  "downloads": 2000000,
  "tags": [{"name": "Programming Language"}]
}"#;

	const UPDATE: &str = r#"[{
  "version": "263.8311.100",
  "channel": "",
  "sinceUntil": "263.8311 - 263.*",
  "compatibleVersions": {"PYCHARM": "build 263.8311 - 263.*", "IDEA_COMMUNITY": "build 263.8311"}
}]"#;

	struct FakeClient {
		requests:  Mutex<Vec<HttpRequest>>,
		responses: Mutex<VecDeque<Result<HttpResponse, WebError>>>,
	}

	impl FakeClient {
		fn new(responses: impl IntoIterator<Item = Result<HttpResponse, WebError>>) -> Self {
			Self {
				requests:  Mutex::new(Vec::new()),
				responses: Mutex::new(responses.into_iter().collect()),
			}
		}

		fn urls(&self) -> Vec<String> {
			self
				.requests
				.lock()
				.iter()
				.map(|request| request.url.as_str().to_owned())
				.collect()
		}
	}

	impl HttpClient for FakeClient {
		fn get(
			&self,
			request: HttpRequest,
		) -> impl Future<Output = Result<HttpResponse, WebError>> + Send + '_ {
			self.requests.lock().push(request);
			ready(
				self
					.responses
					.lock()
					.pop_front()
					.expect("unexpected HTTP request"),
			)
		}
	}

	fn response(status: u16, content_type: &str, body: impl Into<Bytes>) -> HttpResponse {
		HttpResponse {
			final_url: "https://example.test/".into(),
			status,
			content_type: Some(content_type.into()),
			headers: SmallVec::new(),
			body: body.into(),
		}
	}

	fn parse(value: &str) -> Url {
		Url::parse(value).unwrap()
	}

	#[tokio::test]
	async fn cisa_kev_renders_only_the_named_cve() {
		let client = FakeClient::new([Ok(response(200, "application/json", KEV_FEED))]);
		let result = render(
			&client,
			&parse("https://www.cisa.gov/known-exploited-vulnerabilities/CVE-2021-44228"),
		)
		.await
		.unwrap()
		.unwrap();

		assert_eq!(client.urls(), [KEV_FEED_URL]);
		let content = result.content.as_str();
		assert!(content.starts_with("# CVE-2021-44228\n"), "{content}");
		assert!(content.contains("**Vendor:** Apache"), "{content}");
		assert!(content.contains("**Known Ransomware Campaign Use:** Known"), "{content}");
		assert!(content.contains("**CWEs:** CWE-20, CWE-400"), "{content}");
		assert!(content.contains("## Required Action\n\nApply updates."), "{content}");
		assert!(!content.contains("CVE-2021-45046"), "{content}");
		assert_eq!(result.method.as_str(), "cisa-kev");
	}

	#[tokio::test]
	async fn cisa_kev_accepts_the_cve_in_the_query() {
		let client = FakeClient::new([Ok(response(200, "application/json", KEV_FEED))]);
		let result = render(
			&client,
			&parse(
				"https://www.cisa.gov/known-exploited-vulnerabilities-catalog?field_cve=cve-2021-45046",
			),
		)
		.await
		.unwrap()
		.unwrap();

		assert!(result.content.as_str().starts_with("# CVE-2021-45046\n"));
	}

	#[tokio::test]
	async fn cisa_kev_returns_none_when_the_named_cve_is_absent() {
		let client = FakeClient::new([Ok(response(200, "application/json", KEV_FEED))]);
		let result = render(
			&client,
			&parse("https://www.cisa.gov/known-exploited-vulnerabilities/CVE-1999-0001"),
		)
		.await
		.unwrap();

		assert!(result.is_none());
		assert_eq!(client.urls().len(), 1);
	}

	#[tokio::test]
	async fn urls_without_an_entry_decline_without_a_request() {
		for url_text in [
			"https://www.cisa.gov/known-exploited-vulnerabilities-catalog",
			"https://pub.dev/",
			"https://pub.dev/documentation/http/latest/",
			"https://addons.mozilla.org/en-US/firefox/",
			"https://plugins.jetbrains.com/",
			"https://plugins.jetbrains.com/plugin/python-community-edition",
		] {
			let client = FakeClient::new([]);
			let result = render(&client, &parse(url_text)).await.unwrap();
			assert!(result.is_none(), "{url_text}");
			assert!(client.urls().is_empty(), "{url_text}");
		}
	}

	#[tokio::test]
	async fn pub_dev_renders_the_package_from_a_sub_page_with_its_readme() {
		let client = FakeClient::new([
			Ok(response(200, "application/json", PUB_API)),
			Ok(response(200, "text/html", PUB_PAGE)),
		]);
		let result = render(&client, &parse("https://pub.dev/packages/http/versions"))
			.await
			.unwrap()
			.unwrap();

		assert_eq!(client.urls(), [
			"https://pub.dev/api/packages/http",
			"https://pub.dev/packages/http"
		]);
		let content = result.content.as_str();
		assert!(content.starts_with("# http\n"), "{content}");
		assert!(content.contains("**Latest:** 1.2.2 · **Published:** 2024-05-01"), "{content}");
		assert!(content.contains("**Homepage:** https://example.dev/http"), "{content}");
		assert!(content.contains("**SDK:** sdk: ^3.4.0"), "{content}");
		assert!(content.contains("## Dependencies (2)"), "{content}");
		assert!(content.contains("- async: ^2.11.0"), "{content}");
		assert!(content.contains("## README"), "{content}");
		assert!(content.contains("composable, multi-platform"), "{content}");
		assert!(!content.contains("side"), "{content}");
		assert_eq!(result.method.as_str(), "pub.dev");
	}

	#[tokio::test]
	async fn pub_dev_keeps_the_api_render_when_the_page_has_no_readme() {
		let client = FakeClient::new([
			Ok(response(200, "application/json", PUB_API)),
			Ok(response(404, "text/html", "not found")),
		]);
		let result = render(&client, &parse("https://pub.dev/packages/http"))
			.await
			.unwrap()
			.unwrap();

		assert!(result.content.as_str().contains("**Latest:** 1.2.2"));
		assert!(!result.content.as_str().contains("## README"));
	}

	#[tokio::test]
	async fn firefox_addon_slug_is_read_after_addon_on_a_sub_page() {
		let client = FakeClient::new([Ok(response(200, "application/json", ADDON))]);
		let result = render(
			&client,
			&parse("https://addons.mozilla.org/en-US/firefox/addon/ublock-origin/reviews/"),
		)
		.await
		.unwrap()
		.unwrap();

		assert_eq!(client.urls(), ["https://addons.mozilla.org/api/v5/addons/addon/ublock-origin/"]);
		let content = result.content.as_str();
		assert!(content.starts_with("# uBlock Origin\n"), "{content}");
		assert!(content.contains("Finally, an efficient blocker."), "{content}");
		assert!(content.contains("**Author:** Raymond Hill"), "{content}");
		assert!(content.contains("**Rating:** 4.80"), "{content}");
		assert!(content.contains("**Version:** 1.66.4"), "{content}");
		assert!(content.contains("**License:** GPL-3.0"), "{content}");
		assert!(content.contains("Blocks ads and trackers."), "{content}");
		assert!(content.contains("## Permissions (2)"), "{content}");
		assert_eq!(result.method.as_str(), "firefox-addons");
	}

	#[tokio::test]
	async fn jetbrains_plugin_id_is_the_leading_digits_and_both_endpoints_are_read() {
		let client = FakeClient::new([
			Ok(response(200, "application/json", PLUGIN)),
			Ok(response(200, "application/json", UPDATE)),
		]);
		let result = render(
			&client,
			&parse("https://plugins.jetbrains.com/plugin/7322-python-community-edition"),
		)
		.await
		.unwrap()
		.unwrap();

		let urls = client.urls();
		assert!(urls.contains(&"https://plugins.jetbrains.com/api/plugins/7322".to_owned()));
		assert!(
			urls.contains(&"https://plugins.jetbrains.com/api/plugins/7322/updates?size=1".to_owned())
		);
		let content = result.content.as_str();
		assert!(content.starts_with("# Python Community Edition\n"), "{content}");
		assert!(content.contains("**Plugin ID:** 7322"), "{content}");
		assert!(content.contains("**Vendor:** JetBrains s.r.o."), "{content}");
		assert!(content.contains("**Rating:** 4.50"), "{content}");
		assert!(content.contains("**Tags:** Programming Language"), "{content}");
		assert!(content.contains("**Version:** 263.8311.100"), "{content}");
		assert!(content.contains("**Build Compatibility:** 263.8311 - 263.*"), "{content}");
		assert!(content.contains("- PYCHARM: build 263.8311 - 263.*"), "{content}");
		assert_eq!(result.method.as_str(), "jetbrains-marketplace");
	}

	#[tokio::test]
	async fn failed_extractor_requests_decline_instead_of_erroring() {
		let client = FakeClient::new([Ok(response(503, "text/plain", "down"))]);
		let result = render(&client, &parse("https://pub.dev/packages/http"))
			.await
			.unwrap();
		assert!(result.is_none());

		let client = FakeClient::new([Ok(response(200, "text/html", "<html>not json</html>"))]);
		let result =
			render(&client, &parse("https://addons.mozilla.org/en-US/firefox/addon/ublock-origin/"))
				.await
				.unwrap();
		assert!(result.is_none());
	}

	#[tokio::test]
	async fn flag_on_never_falls_through_to_the_catalog_and_flag_off_keeps_it() {
		// With the flag on, an absent CVE costs one feed fetch and declines. The queued
		// feed is the only response, so a second request (the catalog's own feed
		// fetch) would panic.
		let client = FakeClient::new([Ok(response(200, "application/json", KEV_FEED))]);
		let result = scrapers::render_with(
			&client,
			&parse("https://www.cisa.gov/known-exploited-vulnerabilities/CVE-1999-0001"),
			true,
		)
		.await
		.unwrap();
		assert!(result.is_none());
		assert_eq!(client.urls(), [KEV_FEED_URL]);

		// With the flag off, the unchanged catalog path still fetches the same feed.
		let client = FakeClient::new([Ok(response(200, "application/json", KEV_FEED))]);
		let _ = scrapers::render_with(
			&client,
			&parse("https://www.cisa.gov/known-exploited-vulnerabilities/CVE-1999-0001"),
			false,
		)
		.await
		.unwrap();
		assert_eq!(client.urls(), [KEV_FEED_URL]);
	}

	#[test]
	fn recognizes_only_the_owned_hosts() {
		assert!(recognizes(&parse(
			"https://www.cisa.gov/known-exploited-vulnerabilities/CVE-2021-44228"
		)));
		assert!(recognizes(&parse("https://pub.dev/packages/http")));
		assert!(recognizes(&parse("https://addons.mozilla.org/en-US/firefox/addon/x/")));
		assert!(recognizes(&parse("https://plugins.jetbrains.com/plugin/1-x")));
		assert!(!recognizes(&parse("https://pub.dartlang.org/packages/http")));
		assert!(!recognizes(&parse("https://www.cisa.gov/news-events/alerts")));
		assert!(!recognizes(&parse("https://mozilla.org/en-US/firefox/addon/x/")));
	}

	#[test]
	fn finds_the_first_cve_id_in_either_case() {
		assert_eq!(find_cve_id("/x/cve-2021-44228/y").as_deref(), Some("CVE-2021-44228"));
		assert_eq!(find_cve_id("CVE-2024-1234567").as_deref(), Some("CVE-2024-1234567"));
		assert_eq!(find_cve_id("CVE-2024-123"), None);
		assert_eq!(find_cve_id("no id here"), None);
	}

	#[tokio::test]
	async fn sec_edgar_renders_every_cik_url_shape_from_one_submissions_fetch() {
		for url_text in [
			"https://www.sec.gov/cgi-bin/browse-edgar?action=getcompany&CIK=0000320193&type=10-K",
			"https://www.sec.gov/cgi-bin/browse-edgar?action=getcompany&CIK=320193",
			"https://www.sec.gov/cik/320193",
			"https://data.sec.gov/submissions/CIK0000320193.json",
			"https://www.sec.gov/Archives/edgar/data/320193/000032019324000123/",
		] {
			let client = FakeClient::new([Ok(response(200, "application/json", EDGAR_SUBMISSIONS))]);
			let result = render(&client, &parse(url_text))
				.await
				.unwrap_or_else(|error| panic!("{url_text}: {error:?}"))
				.unwrap_or_else(|| panic!("{url_text} declined"));

			assert_eq!(
				client.urls(),
				["https://data.sec.gov/submissions/CIK0000320193.json"],
				"{url_text}"
			);
			assert_eq!(result.method.as_str(), "sec-edgar", "{url_text}");
		}
	}

	#[tokio::test]
	async fn sec_edgar_renders_the_company_and_its_recent_filings() {
		let client = FakeClient::new([Ok(response(200, "application/json", EDGAR_SUBMISSIONS))]);
		let result = render(&client, &parse("https://www.sec.gov/cik/320193"))
			.await
			.unwrap()
			.unwrap();
		let content = result.content.as_str();

		assert!(content.starts_with("# Apple Inc.\n"), "{content}");
		assert!(content.contains("**CIK:** 0000320193"), "{content}");
		assert!(content.contains("**SIC:** 3571 Electronic Computers"), "{content}");
		assert!(content.contains("**Tickers:** AAPL (Nasdaq), AAPL-PQ"), "{content}");
		assert!(content.contains("**Former Names:** Apple Computer, Inc."), "{content}");
		assert!(content.contains("| 10-K | 2024-11-01 | 2024-09-28 | 10-K | [aapl-20240928.htm](https://www.sec.gov/Archives/edgar/data/320193/000032019324000123/aapl-20240928.htm) |"), "{content}");
		assert!(content.contains("8-K / Results"), "{content}");
		assert!(content.contains("| 8-K | 2024-10-31 |  |"), "{content}");
	}

	#[tokio::test]
	async fn sec_edgar_declines_without_a_cik_or_with_an_unparsable_body() {
		for url_text in [
			"https://www.sec.gov/cgi-bin/browse-edgar?action=getcompany&company=apple",
			"https://www.sec.gov/cik/0",
			"https://www.sec.gov/cik/12345678901",
			"https://www.sec.gov/cik/AAPL",
			"https://www.sec.gov/edgar/search/",
		] {
			let client = FakeClient::new([]);
			assert!(render(&client, &parse(url_text)).await.unwrap().is_none(), "{url_text}");
			assert!(client.urls().is_empty(), "{url_text}");
		}

		let client =
			FakeClient::new([Ok(response(200, "application/json", "<html>not json</html>"))]);
		assert!(
			render(&client, &parse("https://www.sec.gov/cik/320193"))
				.await
				.unwrap()
				.is_none()
		);
		let client = FakeClient::new([Err(WebError::Request("boom".into()))]);
		assert!(
			render(&client, &parse("https://www.sec.gov/cik/320193"))
				.await
				.unwrap()
				.is_none()
		);
	}

	#[tokio::test]
	async fn semantic_scholar_renders_the_paper_from_a_paper_url() {
		let client = FakeClient::new([Ok(response(200, "application/json", SCHOLAR_PAPER))]);
		let result = render(
			&client,
			&parse("https://www.semanticscholar.org/paper/Attention-is-All-you-Need/204e3073870fae3d05bcbc2f6a8e263d9b72e776"),
		)
		.await
		.unwrap()
		.unwrap();

		assert_eq!(client.urls(), [
			"https://api.semanticscholar.org/graph/v1/paper/204e3073870fae3d05bcbc2f6a8e263d9b72e776?fields=title,abstract,authors,year,venue,publicationDate,citationCount,referenceCount,influentialCitationCount,fieldsOfStudy,tldr,externalIds,openAccessPdf"
		]);
		let content = result.content.as_str();
		assert!(content.starts_with("# Attention is All you Need\n"), "{content}");
		assert!(content.contains("**Authors:** Ashish Vaswani, Noam Shazeer"), "{content}");
		assert!(content.contains("**Year:** 2017"), "{content}");
		assert!(content.contains("**Citations:** 150,000"), "{content}");
		assert!(
			content.contains("## TLDR\n\nA new network architecture based only on attention."),
			"{content}"
		);
		assert!(content.contains("- **ArXiv:** 1706.03762"), "{content}");
		assert!(content.contains("- **CorpusId:** 13756489"), "{content}");
		assert!(
			content.contains("**Open-access PDF:** https://arxiv.org/pdf/1706.03762"),
			"{content}"
		);
		assert_eq!(result.method.as_str(), "semantic-scholar");
	}

	#[tokio::test]
	async fn semantic_scholar_declines_a_url_without_a_paper_id() {
		for url_text in [
			"https://www.semanticscholar.org/",
			"https://www.semanticscholar.org/author/Vaswani/1234",
			"https://www.semanticscholar.org/paper/Attention-is-All-you-Need/204e3073870",
		] {
			let client = FakeClient::new([]);
			assert!(render(&client, &parse(url_text)).await.unwrap().is_none(), "{url_text}");
			assert!(client.urls().is_empty(), "{url_text}");
		}
	}

	#[test]
	fn recognizes_edgar_and_scholar_hosts() {
		assert!(recognizes(&parse("https://www.sec.gov/cik/320193")));
		assert!(recognizes(&parse("https://data.sec.gov/submissions/CIK0000320193.json")));
		assert!(recognizes(&parse(
			"https://www.semanticscholar.org/paper/x/204e3073870fae3d05bcbc2f6a8e263d9b72e776"
		)));
		assert!(recognizes(&parse("https://efts.sec.gov/LATEST/search-index?q=x")));
		assert!(!recognizes(&parse("https://notsec.gov/cik/320193")));
		assert!(!recognizes(&parse("https://semanticscholar.com/paper/x")));
	}

	#[test]
	fn normalizes_cik_to_ten_digits() {
		assert_eq!(normalize_cik("320193").as_deref(), Some("0000320193"));
		assert_eq!(normalize_cik("0000320193").as_deref(), Some("0000320193"));
		assert_eq!(normalize_cik("0"), None);
		assert_eq!(normalize_cik("12345678901"), None);
		assert_eq!(normalize_cik("32a193"), None);
	}
}
