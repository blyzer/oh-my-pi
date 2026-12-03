//! Deterministic per-site extractors for CISA KEV, pub.dev, Firefox add-ons and
//! the JetBrains Marketplace (ADR 0055, decision D3, slice S3).
//!
//! Each extractor derives its API endpoint from the authored URL and renders
//! the response. No model is involved. A recognized URL that yields no entry
//! (no CVE id, a failed request, an unparsable body, an absent CVE) returns
//! Ok(None). The caller then runs the generic fetch pipeline and never
//! the catalog, because the catalog answers these hosts with the wrong content.
//! The registry enables this module only while sv_read_site_extractors is on.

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

/// A site this module renders itself. Recognition is by host and path only;
/// whether the URL names an entry is decided afterwards by identify.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Site {
	CisaKev,
	PubDev,
	FirefoxAddon,
	JetBrains,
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
	}
}

fn recognize(url: &Url) -> Option<Site> {
	let host = url.host_str()?.to_ascii_lowercase();
	let host = host.trim_start_matches("www.");
	match host {
		"pub.dev" => Some(Site::PubDev),
		"addons.mozilla.org" => Some(Site::FirefoxAddon),
		"plugins.jetbrains.com" => Some(Site::JetBrains),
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
		Site::CisaKev => None,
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
	fn recognizes_only_the_four_owned_hosts() {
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
}
