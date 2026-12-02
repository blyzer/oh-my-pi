//! Long-tail public-site extractor catalog.
//!
//! The table follows registry order. Matching is deliberately separate from
//! rendering so a recognized URL may decline and fall through to the
//! generic bounded fetch pipeline.

use std::{fmt::Write as _, str};

use omp_core::USER_AGENT;
use serde_json::Value;
use url::Url;

use crate::read::web::types::{HttpClient, HttpRequest, RenderResult, WebError};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, strum::Display)]
#[strum(serialize_all = "title_case")]
enum Site {
	Vimeo,
	Spotify,
	Discogs,
	MusicBrainz,
	Rawg,
	Bluesky,
	Mastodon,
	Lemmy,
	Lobsters,
	Discourse,
	DevTo,
	ReadTheDocs,
	Searchcode,
	Sourcegraph,
	Tldr,
	CheatSh,
	FirefoxAddons,
	VscodeMarketplace,
	NuGet,
	Chocolatey,
	Clojars,
	Brew,
	DockerHub,
	Fdroid,
	Flathub,
	GoPkg,
	Hex,
	Packagist,
	PubDev,
	Maven,
	JetBrainsMarketplace,
	OpenVsx,
	ArtifactHub,
	RubyGems,
	Terraform,
	Aur,
	Hackage,
	MetaCpan,
	Repology,
	Snapcraft,
	Ollama,
	Biorxiv,
	Crossref,
	Iacr,
	Orcid,
	SemanticScholar,
	PubMed,
	Rfc,
	CisaKev,
	Nvd,
	Osv,
	CoinGecko,
	OpenCorporates,
	SecEdgar,
	OpenLibrary,
	ChooseALicense,
	W3c,
	Spdx,
	Wikidata,
}

const ALL: [Site; 59] = [
	Site::Vimeo,
	Site::Spotify,
	Site::Discogs,
	Site::MusicBrainz,
	Site::Rawg,
	Site::Bluesky,
	Site::Mastodon,
	Site::Lemmy,
	Site::Lobsters,
	Site::Discourse,
	Site::DevTo,
	Site::ReadTheDocs,
	Site::Searchcode,
	Site::Sourcegraph,
	Site::Tldr,
	Site::CheatSh,
	Site::FirefoxAddons,
	Site::VscodeMarketplace,
	Site::NuGet,
	Site::Chocolatey,
	Site::Clojars,
	Site::Brew,
	Site::DockerHub,
	Site::Fdroid,
	Site::Flathub,
	Site::GoPkg,
	Site::Hex,
	Site::Packagist,
	Site::PubDev,
	Site::Maven,
	Site::JetBrainsMarketplace,
	Site::OpenVsx,
	Site::ArtifactHub,
	Site::RubyGems,
	Site::Terraform,
	Site::Aur,
	Site::Hackage,
	Site::MetaCpan,
	Site::Repology,
	Site::Snapcraft,
	Site::Ollama,
	Site::Biorxiv,
	Site::Crossref,
	Site::Iacr,
	Site::Orcid,
	Site::SemanticScholar,
	Site::PubMed,
	Site::Rfc,
	Site::CisaKev,
	Site::Nvd,
	Site::Osv,
	Site::CoinGecko,
	Site::OpenCorporates,
	Site::SecEdgar,
	Site::OpenLibrary,
	Site::ChooseALicense,
	Site::W3c,
	Site::Spdx,
	Site::Wikidata,
];

pub(super) fn matches(url: &Url) -> bool {
	find(url).is_some()
}

pub(super) async fn render<C: HttpClient + Sync>(
	client: &C,
	url: &Url,
) -> Result<Option<RenderResult>, WebError> {
	let Some(site) = find(url) else {
		return Ok(None);
	};
	let Some(api_url) = api_url(site, url) else {
		return Ok(None);
	};
	let Ok(response) = client
		.get(HttpRequest::new(api_url).with_header("User-Agent", USER_AGENT))
		.await
	else {
		return Ok(None);
	};
	if !response.is_success() {
		return Ok(None);
	}
	let content_type = response.header("content-type").unwrap_or("");
	let mut markdown = String::new();
	writeln!(markdown, "# {site}\n").expect("writing markdown to a string");
	writeln!(markdown, "**Source:** {url}\n").expect("writing markdown to a string");
	if content_type.contains("json")
		|| response
			.body
			.first()
			.is_some_and(|byte| matches!(byte, b'{' | b'['))
	{
		let Ok(value) = serde_json::from_slice::<Value>(&response.body) else {
			return Ok(None);
		};
		render_json(&mut markdown, &value, 0);
	} else {
		let Ok(text) = str::from_utf8(&response.body) else {
			return Ok(None);
		};
		if text.trim().is_empty() || text.contains("<html") || text.contains("<!DOCTYPE") {
			return Ok(None);
		}
		markdown.push_str("```text\n");
		markdown.push_str(text.trim());
		markdown.push_str("\n```\n");
	}
	Ok(Some(RenderResult::markdown(&markdown, "catalog")))
}

fn find(url: &Url) -> Option<Site> {
	ALL.into_iter().find(|site| site_matches(*site, url))
}

fn site_matches(site: Site, url: &Url) -> bool {
	let host = url
		.host_str()
		.unwrap_or("")
		.trim_start_matches("www.")
		.to_ascii_lowercase();
	let path = url.path();
	match site {
		Site::Vimeo => host == "vimeo.com" || host == "player.vimeo.com",
		Site::Spotify => host == "open.spotify.com",
		Site::Discogs => host.ends_with("discogs.com"),
		Site::MusicBrainz => host == "musicbrainz.org",
		Site::Rawg => host == "rawg.io",
		Site::Bluesky => host == "bsky.app",
		Site::Mastodon => path.contains("/@") || path.starts_with("/users/"),
		Site::Lemmy => path.starts_with("/post/") || path.starts_with("/c/"),
		Site::Lobsters => host == "lobste.rs",
		Site::Discourse => path.starts_with("/t/") && !host.ends_with("reddit.com"),
		Site::DevTo => host == "dev.to",
		Site::ReadTheDocs => host.ends_with("readthedocs.io") || host == "readthedocs.org",
		Site::Searchcode => host == "searchcode.com",
		Site::Sourcegraph => host == "sourcegraph.com",
		Site::Tldr => host == "tldr.inbrowser.app" || host == "tldr.sh",
		Site::CheatSh => host == "cheat.sh" || host == "cht.sh",
		Site::FirefoxAddons => host == "addons.mozilla.org",
		Site::VscodeMarketplace => host == "marketplace.visualstudio.com",
		Site::NuGet => host == "nuget.org" || host == "www.nuget.org",
		Site::Chocolatey => host.ends_with("chocolatey.org"),
		Site::Clojars => host == "clojars.org",
		Site::Brew => host == "formulae.brew.sh",
		Site::DockerHub => host == "hub.docker.com",
		Site::Fdroid => host == "f-droid.org",
		Site::Flathub => host == "flathub.org",
		Site::GoPkg => host == "pkg.go.dev",
		Site::Hex => host == "hex.pm",
		Site::Packagist => host == "packagist.org",
		Site::PubDev => host == "pub.dev",
		Site::Maven => {
			matches!(host.as_str(), "mvnrepository.com" | "central.sonatype.com" | "search.maven.org")
		},
		Site::JetBrainsMarketplace => host == "plugins.jetbrains.com",
		Site::OpenVsx => host == "open-vsx.org",
		Site::ArtifactHub => host == "artifacthub.io",
		Site::RubyGems => host == "rubygems.org",
		Site::Terraform => host == "registry.terraform.io",
		Site::Aur => host == "aur.archlinux.org",
		Site::Hackage => host == "hackage.haskell.org",
		Site::MetaCpan => host == "metacpan.org",
		Site::Repology => host == "repology.org",
		Site::Snapcraft => host == "snapcraft.io",
		Site::Ollama => host == "ollama.com" || host == "ollama.ai",
		Site::Biorxiv => matches!(host.as_str(), "biorxiv.org" | "medrxiv.org"),
		Site::Crossref => matches!(host.as_str(), "doi.org" | "dx.doi.org"),
		Site::Iacr => host == "eprint.iacr.org",
		Site::Orcid => host == "orcid.org",
		Site::SemanticScholar => host == "semanticscholar.org",
		Site::PubMed => host == "pubmed.ncbi.nlm.nih.gov",
		Site::Rfc => host == "rfc-editor.org" || host == "www.rfc-editor.org",
		Site::CisaKev => {
			host.ends_with("cisa.gov") && path.contains("known-exploited-vulnerabilities")
		},
		Site::Nvd => host == "nvd.nist.gov",
		Site::Osv => host == "osv.dev",
		Site::CoinGecko => host.ends_with("coingecko.com"),
		Site::OpenCorporates => host == "opencorporates.com",
		Site::SecEdgar => host == "sec.gov" || host.ends_with(".sec.gov"),
		Site::OpenLibrary => host == "openlibrary.org",
		Site::ChooseALicense => host == "choosealicense.com",
		Site::W3c => host == "w3.org" || host == "www.w3.org",
		Site::Spdx => host == "spdx.org",
		Site::Wikidata => host == "wikidata.org" || host == "www.wikidata.org",
	}
}

fn segments(url: &Url) -> Vec<&str> {
	url.path_segments()
		.map_or_else(Vec::new, |parts| parts.filter(|part| !part.is_empty()).collect())
}

fn api_url(site: Site, url: &Url) -> Option<String> {
	let parts = segments(url);
	let last = parts.last().copied()?;
	let host = url.host_str()?.trim_start_matches("www.");
	let endpoint = match site {
		Site::Vimeo => format!("https://vimeo.com/api/oembed.json?url={url}"),
		Site::Spotify => format!("https://open.spotify.com/oembed?url={url}"),
		Site::Discogs => format!("https://api.discogs.com/{}/{}", if parts.contains(&"master") { "masters" } else { "releases" }, last),
		Site::MusicBrainz => format!("https://musicbrainz.org/ws/2/{}/{last}?fmt=json&inc=aliases+tags+ratings", parts.first().copied().unwrap_or("recording")),
		Site::Rawg => return None,
		Site::Bluesky => format!("https://public.api.bsky.app/xrpc/app.bsky.feed.getPostThread?uri=at://{}/{}/{}", parts.get(1)?, "app.bsky.feed.post", last),
		Site::Mastodon => format!("{}://{host}/api/v1/statuses/{last}", url.scheme()),
		Site::Lemmy => format!("{}://{host}/api/v3/post?id={last}", url.scheme()),
		Site::Lobsters => format!("https://lobste.rs/s/{last}.json"),
		Site::Discourse => format!("{}://{host}/t/{last}.json?include_raw=1", url.scheme()),
		Site::DevTo => format!("https://dev.to/api/articles/{}", parts.join("/")),
		Site::ReadTheDocs => format!("https://readthedocs.org/api/v3/projects/{last}/"),
		Site::Searchcode => format!("https://searchcode.com/api/codesearch_I/?q={last}"),
		Site::Sourcegraph => return None,
		Site::Tldr => format!("https://raw.githubusercontent.com/tldr-pages/tldr/main/pages/common/{last}.md"),
		Site::CheatSh => format!("https://cheat.sh/{last}?T"),
		Site::FirefoxAddons => format!("https://addons.mozilla.org/api/v5/addons/addon/{last}/"),
		Site::VscodeMarketplace => return None,
		Site::NuGet => format!("https://api.nuget.org/v3/registration5-semver1/{}/index.json", last.to_ascii_lowercase()),
		Site::Chocolatey => format!("https://community.chocolatey.org/api/v2/Packages()?$filter=Id%20eq%20'{last}'&$top=1"),
		Site::Clojars => format!("https://clojars.org/api/artifacts/{}", parts.join("/")),
		Site::Brew => format!("https://formulae.brew.sh/api/{}/{last}.json", if parts.contains(&"cask") { "cask" } else { "formula" }),
		Site::DockerHub => format!("https://hub.docker.com/v2/repositories/{}", parts.iter().skip_while(|part| **part != "r").skip(1).copied().collect::<Vec<_>>().join("/")),
		Site::Fdroid => format!("https://f-droid.org/api/v1/packages/{last}"),
		Site::Flathub => format!("https://flathub.org/api/v2/appstream/{last}"),
		Site::GoPkg => format!("https://proxy.golang.org/{}/@latest", parts.join("/")),
		Site::Hex => format!("https://hex.pm/api/packages/{last}"),
		Site::Packagist => format!("https://repo.packagist.org/p2/{}.json", parts.iter().skip(1).copied().collect::<Vec<_>>().join("/")),
		Site::PubDev => format!("https://pub.dev/api/packages/{last}"),
		Site::Maven => format!("https://search.maven.org/solrsearch/select?q={last}&rows=20&wt=json"),
		Site::JetBrainsMarketplace => format!("https://plugins.jetbrains.com/api/plugins/{last}"),
		Site::OpenVsx => format!("https://open-vsx.org/api/{}/{}", parts.get(parts.len().saturating_sub(2))?, last),
		Site::ArtifactHub => format!("https://artifacthub.io/api/v1/packages/{}", parts.iter().skip(1).copied().collect::<Vec<_>>().join("/")),
		Site::RubyGems => format!("https://rubygems.org/api/v1/gems/{last}.json"),
		Site::Terraform => format!("https://registry.terraform.io/v1/modules/{}", parts.iter().skip(1).copied().collect::<Vec<_>>().join("/")),
		Site::Aur => format!("https://aur.archlinux.org/rpc/?v=5&type=info&arg={last}"),
		Site::Hackage => format!("https://hackage.haskell.org/package/{last}/{last}.json"),
		Site::MetaCpan => format!("https://fastapi.metacpan.org/v1/release/{last}"),
		Site::Repology => format!("https://repology.org/api/v1/project/{last}"),
		Site::Snapcraft => format!("https://api.snapcraft.io/v2/snaps/info/{last}"),
		Site::Ollama => format!("https://ollama.com/api/tags/{last}"),
		Site::Biorxiv => format!("https://api.{host}/details/{}/{last}/na/json", host.split('.').next()?),
		Site::Crossref => format!("https://api.crossref.org/works/{}", parts.join("/")),
		Site::Iacr => format!("https://eprint.iacr.org/{}/{}.json", parts.first()?, last),
		Site::Orcid => format!("https://pub.orcid.org/v3.0/{last}/record"),
		Site::SemanticScholar => format!("https://api.semanticscholar.org/graph/v1/paper/{last}?fields=title,abstract,authors,year,citationCount,url"),
		Site::PubMed => format!("https://eutils.ncbi.nlm.nih.gov/entrez/eutils/esummary.fcgi?db=pubmed&id={last}&retmode=json"),
		Site::Rfc => format!("https://www.rfc-editor.org/rfc/{last}.json"),
		Site::CisaKev => "https://www.cisa.gov/sites/default/files/feeds/known_exploited_vulnerabilities.json".to_owned(),
		Site::Nvd => format!("https://services.nvd.nist.gov/rest/json/cves/2.0?cveId={last}"),
		Site::Osv => format!("https://api.osv.dev/v1/vulns/{last}"),
		Site::CoinGecko => format!("https://api.coingecko.com/api/v3/coins/{last}?localization=false&tickers=false&community_data=false&developer_data=false"),
		Site::OpenCorporates => format!("https://api.opencorporates.com/v0.4/companies/search?q={last}"),
		Site::SecEdgar => return None,
		Site::OpenLibrary => format!("https://openlibrary.org/{}.json", parts.join("/")),
		Site::ChooseALicense => format!("https://api.github.com/repos/github/choosealicense.com/contents/_licenses/{last}.txt"),
		Site::W3c => return None,
		Site::Spdx => format!("https://raw.githubusercontent.com/spdx/license-list-data/main/json/details/{last}.json"),
		Site::Wikidata => format!("https://www.wikidata.org/wiki/Special:EntityData/{last}.json"),
	};
	Some(endpoint)
}

fn render_json(markdown: &mut String, value: &Value, depth: usize) {
	if depth > 5 || markdown.len() >= 450_000 {
		return;
	}
	match value {
		Value::Object(fields) => {
			for (key, value) in fields.iter().take(80) {
				match value {
					Value::Null => {},
					Value::Bool(value) => {
						writeln!(markdown, "- **{key}:** {value}").expect("writing markdown to a string");
					},
					Value::Number(value) => {
						writeln!(markdown, "- **{key}:** {value}").expect("writing markdown to a string");
					},
					Value::String(value) if !value.trim().is_empty() => {
						writeln!(markdown, "- **{key}:** {}", value.trim())
							.expect("writing markdown to a string");
					},
					Value::Array(values) if values.iter().all(|item| item.is_string()) => {
						writeln!(
							markdown,
							"- **{key}:** {}",
							values
								.iter()
								.filter_map(Value::as_str)
								.collect::<Vec<_>>()
								.join(", ")
						)
						.expect("writing markdown to a string");
					},
					_ => {
						writeln!(markdown, "\n{}## {key}\n", "#".repeat(depth.min(3)))
							.expect("writing markdown to a string");
						render_json(markdown, value, depth + 1);
					},
				}
			}
		},
		Value::Array(values) => {
			for value in values.iter().take(40) {
				render_json(markdown, value, depth + 1);
			}
		},
		_ => {},
	}
}

#[cfg(test)]
mod tests {
	use url::Url;

	use super::{ALL, Site, api_url, find, matches, site_matches};

	// Characterisation of the 59 catalog rows as they behave today (ADR 0055, S1).
	// A deliberate behaviour change to a row updates its entry in the same commit.

	// (row, canonical URL, endpoint `api_url` builds). `None` marks a row that
	// recognises a URL but builds no endpoint, so `render` falls through to the
	// generic fetch. Several rows carry more than one URL: alternate hosts or path
	// shapes.
	type Case = (Site, &'static str, Option<&'static str>);

	#[rustfmt::skip]
	const CASES: &[Case] = &[
		(Site::Vimeo, "https://vimeo.com/76979871", Some("https://vimeo.com/api/oembed.json?url=https://vimeo.com/76979871")),
		(Site::Vimeo, "https://player.vimeo.com/video/76979871", Some("https://vimeo.com/api/oembed.json?url=https://player.vimeo.com/video/76979871")),
		(Site::Vimeo, "https://www.vimeo.com/76979871", Some("https://vimeo.com/api/oembed.json?url=https://www.vimeo.com/76979871")),
		(Site::Spotify, "https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC", Some("https://open.spotify.com/oembed?url=https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC")),
		(Site::Discogs, "https://www.discogs.com/release/249504-Rick-Astley-Never-Gonna-Give-You-Up", Some("https://api.discogs.com/releases/249504-Rick-Astley-Never-Gonna-Give-You-Up")),
		(Site::Discogs, "https://www.discogs.com/master/96559-Rick-Astley", Some("https://api.discogs.com/masters/96559-Rick-Astley")),
		(Site::MusicBrainz, "https://musicbrainz.org/recording/b9ad642e-b012-41c7-b72a-42cf4911f9ed", Some("https://musicbrainz.org/ws/2/recording/b9ad642e-b012-41c7-b72a-42cf4911f9ed?fmt=json&inc=aliases+tags+ratings")),
		(Site::MusicBrainz, "https://musicbrainz.org/artist/5b11f4ce-a62d-471e-81fc-a69a8278c7da", Some("https://musicbrainz.org/ws/2/artist/5b11f4ce-a62d-471e-81fc-a69a8278c7da?fmt=json&inc=aliases+tags+ratings")),
		(Site::Rawg, "https://rawg.io/games/the-witcher-3-wild-hunt", None),
		(Site::Bluesky, "https://bsky.app/profile/alice.bsky.social/post/3k44deefqdk2g", Some("https://public.api.bsky.app/xrpc/app.bsky.feed.getPostThread?uri=at://alice.bsky.social/app.bsky.feed.post/3k44deefqdk2g")),
		(Site::Bluesky, "https://bsky.app/about", None),
		(Site::Mastodon, "https://mastodon.social/@Gargron/109289231428347849", Some("https://mastodon.social/api/v1/statuses/109289231428347849")),
		(Site::Mastodon, "https://fosstodon.org/users/alice/statuses/110123456789", Some("https://fosstodon.org/api/v1/statuses/110123456789")),
		(Site::Lemmy, "https://lemmy.ml/post/123456", Some("https://lemmy.ml/api/v3/post?id=123456")),
		(Site::Lemmy, "https://lemmy.world/c/rust", Some("https://lemmy.world/api/v3/post?id=rust")),
		(Site::Lobsters, "https://lobste.rs/s/abc123", Some("https://lobste.rs/s/abc123.json")),
		(Site::Discourse, "https://meta.discourse.org/t/1234", Some("https://meta.discourse.org/t/1234.json?include_raw=1")),
		(Site::DevTo, "https://dev.to/ben/welcome-thread", Some("https://dev.to/api/articles/ben/welcome-thread")),
		(Site::ReadTheDocs, "https://readthedocs.org/projects/pip/", Some("https://readthedocs.org/api/v3/projects/pip/")),
		(Site::ReadTheDocs, "https://pip.readthedocs.io/", None),
		(Site::Searchcode, "https://searchcode.com/file/12345/", Some("https://searchcode.com/api/codesearch_I/?q=12345")),
		(Site::Sourcegraph, "https://sourcegraph.com/github.com/golang/go", None),
		(Site::Tldr, "https://tldr.inbrowser.app/pages/common/tar", Some("https://raw.githubusercontent.com/tldr-pages/tldr/main/pages/common/tar.md")),
		(Site::Tldr, "https://tldr.sh/", None),
		(Site::CheatSh, "https://cheat.sh/tar", Some("https://cheat.sh/tar?T")),
		(Site::CheatSh, "https://cht.sh/tar", Some("https://cheat.sh/tar?T")),
		(Site::FirefoxAddons, "https://addons.mozilla.org/en-US/firefox/addon/ublock-origin/", Some("https://addons.mozilla.org/api/v5/addons/addon/ublock-origin/")),
		(Site::VscodeMarketplace, "https://marketplace.visualstudio.com/items?itemName=ms-python.python", None),
		(Site::NuGet, "https://www.nuget.org/packages/Newtonsoft.Json", Some("https://api.nuget.org/v3/registration5-semver1/newtonsoft.json/index.json")),
		(Site::Chocolatey, "https://community.chocolatey.org/packages/git", Some("https://community.chocolatey.org/api/v2/Packages()?$filter=Id%20eq%20'git'&$top=1")),
		(Site::Clojars, "https://clojars.org/ring/ring-core", Some("https://clojars.org/api/artifacts/ring/ring-core")),
		(Site::Brew, "https://formulae.brew.sh/formula/wget", Some("https://formulae.brew.sh/api/formula/wget.json")),
		(Site::Brew, "https://formulae.brew.sh/cask/firefox", Some("https://formulae.brew.sh/api/cask/firefox.json")),
		(Site::DockerHub, "https://hub.docker.com/r/library/nginx", Some("https://hub.docker.com/v2/repositories/library/nginx")),
		(Site::Fdroid, "https://f-droid.org/packages/org.fdroid.fdroid/", Some("https://f-droid.org/api/v1/packages/org.fdroid.fdroid")),
		(Site::Flathub, "https://flathub.org/apps/org.mozilla.firefox", Some("https://flathub.org/api/v2/appstream/org.mozilla.firefox")),
		(Site::GoPkg, "https://pkg.go.dev/github.com/spf13/cobra", Some("https://proxy.golang.org/github.com/spf13/cobra/@latest")),
		(Site::Hex, "https://hex.pm/packages/phoenix", Some("https://hex.pm/api/packages/phoenix")),
		(Site::Packagist, "https://packagist.org/packages/symfony/console", Some("https://repo.packagist.org/p2/symfony/console.json")),
		(Site::PubDev, "https://pub.dev/packages/http", Some("https://pub.dev/api/packages/http")),
		(Site::Maven, "https://mvnrepository.com/artifact/org.apache.commons/commons-lang3", Some("https://search.maven.org/solrsearch/select?q=commons-lang3&rows=20&wt=json")),
		(Site::Maven, "https://central.sonatype.com/artifact/org.apache.commons/commons-lang3", Some("https://search.maven.org/solrsearch/select?q=commons-lang3&rows=20&wt=json")),
		(Site::Maven, "https://search.maven.org/artifact/org.slf4j/slf4j-api", Some("https://search.maven.org/solrsearch/select?q=slf4j-api&rows=20&wt=json")),
		(Site::JetBrainsMarketplace, "https://plugins.jetbrains.com/plugin/7322-python-community-edition", Some("https://plugins.jetbrains.com/api/plugins/7322-python-community-edition")),
		(Site::OpenVsx, "https://open-vsx.org/extension/redhat/java", Some("https://open-vsx.org/api/redhat/java")),
		(Site::ArtifactHub, "https://artifacthub.io/packages/helm/bitnami/nginx", Some("https://artifacthub.io/api/v1/packages/helm/bitnami/nginx")),
		(Site::RubyGems, "https://rubygems.org/gems/rails", Some("https://rubygems.org/api/v1/gems/rails.json")),
		(Site::Terraform, "https://registry.terraform.io/modules/hashicorp/consul/aws/latest", Some("https://registry.terraform.io/v1/modules/hashicorp/consul/aws/latest")),
		(Site::Aur, "https://aur.archlinux.org/packages/yay", Some("https://aur.archlinux.org/rpc/?v=5&type=info&arg=yay")),
		(Site::Hackage, "https://hackage.haskell.org/package/aeson", Some("https://hackage.haskell.org/package/aeson/aeson.json")),
		(Site::MetaCpan, "https://metacpan.org/pod/Moose", Some("https://fastapi.metacpan.org/v1/release/Moose")),
		(Site::Repology, "https://repology.org/project/firefox", Some("https://repology.org/api/v1/project/firefox")),
		(Site::Snapcraft, "https://snapcraft.io/firefox", Some("https://api.snapcraft.io/v2/snaps/info/firefox")),
		(Site::Ollama, "https://ollama.com/library/llama3", Some("https://ollama.com/api/tags/llama3")),
		(Site::Ollama, "https://ollama.ai/library/llama3", Some("https://ollama.com/api/tags/llama3")),
		(Site::Biorxiv, "https://www.biorxiv.org/content/10.1101/2020.03.01.972935v1", Some("https://api.biorxiv.org/details/biorxiv/2020.03.01.972935v1/na/json")),
		(Site::Biorxiv, "https://www.medrxiv.org/content/10.1101/2020.02.20.20025577v1", Some("https://api.medrxiv.org/details/medrxiv/2020.02.20.20025577v1/na/json")),
		(Site::Crossref, "https://doi.org/10.1000/xyz123", Some("https://api.crossref.org/works/10.1000/xyz123")),
		(Site::Crossref, "https://dx.doi.org/10.1038/nature12373", Some("https://api.crossref.org/works/10.1038/nature12373")),
		(Site::Iacr, "https://eprint.iacr.org/2023/1234", Some("https://eprint.iacr.org/2023/1234.json")),
		(Site::Orcid, "https://orcid.org/0000-0002-1825-0097", Some("https://pub.orcid.org/v3.0/0000-0002-1825-0097/record")),
		(Site::SemanticScholar, "https://www.semanticscholar.org/paper/Attention-is-All-you-Need/204e3073870fae3d05bcbc2f6a8e263d9b72e776", Some("https://api.semanticscholar.org/graph/v1/paper/204e3073870fae3d05bcbc2f6a8e263d9b72e776?fields=title,abstract,authors,year,citationCount,url")),
		(Site::PubMed, "https://pubmed.ncbi.nlm.nih.gov/31452104/", Some("https://eutils.ncbi.nlm.nih.gov/entrez/eutils/esummary.fcgi?db=pubmed&id=31452104&retmode=json")),
		(Site::Rfc, "https://www.rfc-editor.org/rfc/rfc9110", Some("https://www.rfc-editor.org/rfc/rfc9110.json")),
		(Site::CisaKev, "https://www.cisa.gov/known-exploited-vulnerabilities-catalog", Some("https://www.cisa.gov/sites/default/files/feeds/known_exploited_vulnerabilities.json")),
		(Site::Nvd, "https://nvd.nist.gov/vuln/detail/CVE-2021-44228", Some("https://services.nvd.nist.gov/rest/json/cves/2.0?cveId=CVE-2021-44228")),
		(Site::Osv, "https://osv.dev/vulnerability/GHSA-jfh8-c2jp-5v3q", Some("https://api.osv.dev/v1/vulns/GHSA-jfh8-c2jp-5v3q")),
		(Site::CoinGecko, "https://www.coingecko.com/en/coins/bitcoin", Some("https://api.coingecko.com/api/v3/coins/bitcoin?localization=false&tickers=false&community_data=false&developer_data=false")),
		(Site::OpenCorporates, "https://opencorporates.com/companies/gb/00102498", Some("https://api.opencorporates.com/v0.4/companies/search?q=00102498")),
		(Site::SecEdgar, "https://www.sec.gov/cgi-bin/browse-edgar?action=getcompany&CIK=0000320193", None),
		(Site::SecEdgar, "https://data.sec.gov/submissions/CIK0000320193.json", None),
		(Site::OpenLibrary, "https://openlibrary.org/works/OL45804W/Fantastic_Mr_Fox", Some("https://openlibrary.org/works/OL45804W/Fantastic_Mr_Fox.json")),
		(Site::ChooseALicense, "https://choosealicense.com/licenses/mit/", Some("https://api.github.com/repos/github/choosealicense.com/contents/_licenses/mit.txt")),
		(Site::W3c, "https://www.w3.org/TR/html52/", None),
		(Site::Spdx, "https://spdx.org/licenses/MIT", Some("https://raw.githubusercontent.com/spdx/license-list-data/main/json/details/MIT.json")),
		(Site::Wikidata, "https://www.wikidata.org/wiki/Q42", Some("https://www.wikidata.org/wiki/Special:EntityData/Q42.json")),
	];

	// One near miss per row, and every near miss must match no row at all. Most
	// are a look-alike host. Mastodon, Lemmy and Discourse match on the path, so
	// their near misses are paths that just miss the shape. The Discourse one is a
	// Reddit thread, which the row's host guard excludes.
	#[rustfmt::skip]
	const NEAR_MISSES: &[(Site, &str)] = &[
		(Site::Vimeo, "https://vimeo.org/76979871"),
		(Site::Spotify, "https://spotify.com/track/4uLU6hMCjMI75M1A2tKUQC"),
		(Site::Discogs, "https://www.discogs.org/release/249504"),
		(Site::MusicBrainz, "https://beta.musicbrainz.org/artist/5b11f4ce-a62d-471e-81fc-a69a8278c7da"),
		(Site::Rawg, "https://rawg.com/games/the-witcher-3-wild-hunt"),
		(Site::Bluesky, "https://bsky.social/profile/alice.bsky.social/post/3k44deefqdk2g"),
		(Site::Mastodon, "https://mastodon.social/about"),
		(Site::Lemmy, "https://lemmy.ml/posts/123456"),
		(Site::Lobsters, "https://lobsters.dev/s/abc123"),
		(Site::Discourse, "https://www.reddit.com/t/abc/1234"),
		(Site::DevTo, "https://dev.to.example.com/ben/welcome-thread"),
		(Site::ReadTheDocs, "https://readthedocs.com/projects/pip/"),
		(Site::Searchcode, "https://searchcode.org/file/12345/"),
		(Site::Sourcegraph, "https://about.sourcegraph.com/blog"),
		(Site::Tldr, "https://tldr.com/pages/common/tar"),
		(Site::CheatSh, "https://cheats.sh/tar"),
		(Site::FirefoxAddons, "https://mozilla.org/en-US/firefox/addon/ublock-origin/"),
		(Site::VscodeMarketplace, "https://visualstudio.com/items?itemName=ms-python.python"),
		(Site::NuGet, "https://api.nuget.org/v3/index.json"),
		(Site::Chocolatey, "https://chocolatey.com/packages/git"),
		(Site::Clojars, "https://clojars.com/ring/ring-core"),
		(Site::Brew, "https://docs.brew.sh/Manpage"),
		(Site::DockerHub, "https://docker.com/r/library/nginx"),
		(Site::Fdroid, "https://fdroid.org/packages/org.fdroid.fdroid/"),
		(Site::Flathub, "https://flathub.com/apps/org.mozilla.firefox"),
		(Site::GoPkg, "https://go.dev/pkg/net/http"),
		(Site::Hex, "https://hexdocs.pm/phoenix"),
		(Site::Packagist, "https://repo.packagist.org/p2/symfony/console.json"),
		(Site::PubDev, "https://pub.dartlang.org/packages/http"),
		(Site::Maven, "https://repo1.maven.org/maven2/org/apache/commons/commons-lang3"),
		(Site::JetBrainsMarketplace, "https://jetbrains.com/plugin/7322-python-community-edition"),
		(Site::OpenVsx, "https://open-vsx.com/extension/redhat/java"),
		(Site::ArtifactHub, "https://artifacthub.com/packages/helm/bitnami/nginx"),
		(Site::RubyGems, "https://guides.rubygems.org/rails"),
		(Site::Terraform, "https://terraform.io/modules/hashicorp/consul/aws"),
		(Site::Aur, "https://archlinux.org/packages/yay"),
		(Site::Hackage, "https://haskell.org/package/aeson"),
		(Site::MetaCpan, "https://fastapi.metacpan.org/v1/release/Moose"),
		(Site::Repology, "https://repology.com/project/firefox"),
		(Site::Snapcraft, "https://api.snapcraft.io/v2/snaps/info/firefox"),
		(Site::Ollama, "https://ollama.org/library/llama3"),
		(Site::Biorxiv, "https://api.biorxiv.org/details/biorxiv/10.1101/2020.03.01.972935/na/json"),
		(Site::Crossref, "https://api.crossref.org/works/10.1000/xyz123"),
		(Site::Iacr, "https://iacr.org/2023/1234"),
		(Site::Orcid, "https://pub.orcid.org/v3.0/0000-0002-1825-0097/record"),
		(Site::SemanticScholar, "https://api.semanticscholar.org/graph/v1/paper/204e3073870fae3d05bcbc2f6a8e263d9b72e776"),
		(Site::PubMed, "https://ncbi.nlm.nih.gov/pubmed/31452104"),
		(Site::Rfc, "https://datatracker.ietf.org/doc/rfc9110/"),
		(Site::CisaKev, "https://www.cisa.gov/news-events/alerts"),
		(Site::Nvd, "https://services.nvd.nist.gov/rest/json/cves/2.0?cveId=CVE-2021-44228"),
		(Site::Osv, "https://api.osv.dev/v1/vulns/GHSA-jfh8-c2jp-5v3q"),
		(Site::CoinGecko, "https://coingecko.org/en/coins/bitcoin"),
		(Site::OpenCorporates, "https://api.opencorporates.com/v0.4/companies/gb/00102498"),
		(Site::SecEdgar, "https://notsec.gov/cgi-bin/browse-edgar"),
		(Site::OpenLibrary, "https://archive.org/details/fantasticmrfox"),
		(Site::ChooseALicense, "https://choosealicense.org/licenses/mit/"),
		(Site::W3c, "https://w3c.org/TR/html52/"),
		(Site::Spdx, "https://spdx.dev/licenses/MIT"),
		(Site::Wikidata, "https://m.wikidata.org/wiki/Q42"),
	];

	// Endpoints that read only the last path segment, so a URL whose last segment
	// is not the identifier (a version, a slug, a file suffix) builds an endpoint
	// for the wrong thing. They pin today's behaviour, not an endorsement of it.
	#[rustfmt::skip]
	const LOSSY: &[(Site, &str, &str)] = &[
		(Site::Lobsters, "https://lobste.rs/s/abc123/some_title", "https://lobste.rs/s/some_title.json"),
		(Site::ReadTheDocs, "https://pip.readthedocs.io/en/stable/", "https://readthedocs.org/api/v3/projects/stable/"),
		(Site::Tldr, "https://tldr.inbrowser.app/pages/linux/tar", "https://raw.githubusercontent.com/tldr-pages/tldr/main/pages/common/tar.md"),
		(Site::CheatSh, "https://cht.sh/python/lambda", "https://cheat.sh/lambda?T"),
		(Site::NuGet, "https://www.nuget.org/packages/Newtonsoft.Json/13.0.1", "https://api.nuget.org/v3/registration5-semver1/13.0.1/index.json"),
		(Site::Chocolatey, "https://community.chocolatey.org/packages/git/2.43.0", "https://community.chocolatey.org/api/v2/Packages()?$filter=Id%20eq%20'2.43.0'&$top=1"),
		(Site::DockerHub, "https://hub.docker.com/_/nginx", "https://hub.docker.com/v2/repositories/"),
		(Site::Maven, "https://mvnrepository.com/artifact/org.apache.commons/commons-lang3/3.14.0", "https://search.maven.org/solrsearch/select?q=3.14.0&rows=20&wt=json"),
		(Site::OpenVsx, "https://open-vsx.org/about", "https://open-vsx.org/api/about/about"),
		(Site::Hackage, "https://hackage.haskell.org/package/aeson-2.2.1.0", "https://hackage.haskell.org/package/aeson-2.2.1.0/aeson-2.2.1.0.json"),
		(Site::Repology, "https://repology.org/project/firefox/versions", "https://repology.org/api/v1/project/versions"),
		(Site::Biorxiv, "https://www.biorxiv.org/content/10.1101/2020.03.01.972935v1.full", "https://api.biorxiv.org/details/biorxiv/2020.03.01.972935v1.full/na/json"),
		(Site::Iacr, "https://eprint.iacr.org/2023", "https://eprint.iacr.org/2023/2023.json"),
		(Site::Rfc, "https://www.rfc-editor.org/rfc/rfc9110.html", "https://www.rfc-editor.org/rfc/rfc9110.html.json"),
		(Site::Spdx, "https://spdx.org/licenses/MIT.html", "https://raw.githubusercontent.com/spdx/license-list-data/main/json/details/MIT.html.json"),
	];

	fn parse(url: &str) -> Url {
		Url::parse(url).unwrap_or_else(|error| panic!("canned url {url} must parse: {error}"))
	}

	#[test]
	fn registry_rows_are_unique() {
		for (index, site) in ALL.iter().enumerate() {
			assert!(!ALL[..index].contains(site), "{site} appears twice in ALL");
		}
	}

	#[test]
	fn every_row_has_a_positive_case_and_a_near_miss() {
		for site in ALL {
			assert!(CASES.iter().any(|(row, ..)| *row == site), "{site} has no positive case");
			assert!(NEAR_MISSES.iter().any(|(row, _)| *row == site), "{site} has no near miss");
		}
	}

	#[test]
	fn each_positive_url_resolves_to_its_own_row() {
		for &(site, url, _) in CASES {
			let parsed = parse(url);
			assert!(site_matches(site, &parsed), "{site} should match {url}");
			assert_eq!(find(&parsed), Some(site), "{url}");
			assert!(matches(&parsed), "{url}");
		}
	}

	#[test]
	fn each_positive_url_builds_its_pinned_endpoint() {
		for &(site, url, expected) in CASES {
			let built = api_url(site, &parse(url));
			assert_eq!(built.as_deref(), expected, "{site}: {url}");
		}
	}

	#[test]
	fn rows_that_decline_by_design_build_no_endpoint() {
		const DECLINING: [Site; 5] =
			[Site::Rawg, Site::Sourcegraph, Site::VscodeMarketplace, Site::SecEdgar, Site::W3c];
		for site in DECLINING {
			let mut cases = CASES.iter().filter(|(row, ..)| *row == site).peekable();
			assert!(cases.peek().is_some(), "{site} has no positive case");
			for &(_, url, _) in cases {
				assert!(api_url(site, &parse(url)).is_none(), "{site}: {url}");
			}
		}
	}

	#[test]
	fn near_miss_hosts_match_no_row() {
		for &(site, url) in NEAR_MISSES {
			let parsed = parse(url);
			assert!(!site_matches(site, &parsed), "{site} must not match {url}");
			assert_eq!(find(&parsed), None, "{url}");
			assert!(!matches(&parsed), "{url}");
		}
	}

	#[test]
	fn path_shaped_rows_accept_any_host() {
		for (url, site) in [
			("https://example.org/@alice/42", Site::Mastodon),
			("https://example.org/users/alice", Site::Mastodon),
			("https://example.org/post/9", Site::Lemmy),
			("https://example.org/c/news", Site::Lemmy),
			("https://example.org/t/abc/9", Site::Discourse),
		] {
			assert_eq!(find(&parse(url)), Some(site), "{url}");
		}
	}

	#[test]
	fn find_prefers_the_earliest_row_in_registry_order() {
		// (url, row `find` returns, a later row that also matches the same url)
		for (url, winner, shadowed) in [
			(
				"https://bsky.app/profile/@alice.bsky.social/post/3k44deefqdk2g",
				Site::Bluesky,
				Site::Mastodon,
			),
			("https://dev.to/@ben/welcome-thread", Site::Mastodon, Site::DevTo),
			("https://dev.to/t/rust", Site::Discourse, Site::DevTo),
			("https://lobste.rs/t/rust", Site::Lobsters, Site::Discourse),
			("https://lobste.rs/c/rust", Site::Lemmy, Site::Lobsters),
		] {
			let parsed = parse(url);
			assert!(site_matches(winner, &parsed), "{winner} should match {url}");
			assert!(site_matches(shadowed, &parsed), "{shadowed} should also match {url}");
			assert_eq!(find(&parsed), Some(winner), "{url}");
		}
	}

	#[test]
	fn suffix_host_rows_accept_hosts_without_a_dot_boundary() {
		// These rows test `host.ends_with("name.tld")`, so a host that merely ends
		// in the same letters matches. The sec.gov row, which tests `.sec.gov`,
		// rejects its look-alike in `NEAR_MISSES`.
		for (url, site) in [
			("https://notdiscogs.com/release/1", Site::Discogs),
			("https://evilreadthedocs.io/en/latest/", Site::ReadTheDocs),
			("https://notchocolatey.org/packages/git", Site::Chocolatey),
			("https://notcoingecko.com/en/coins/bitcoin", Site::CoinGecko),
			("https://notcisa.gov/known-exploited-vulnerabilities", Site::CisaKev),
		] {
			assert_eq!(find(&parse(url)), Some(site), "{url}");
		}
	}

	#[test]
	fn api_url_keeps_todays_lossy_last_segment_endpoints() {
		for &(site, url, expected) in LOSSY {
			let parsed = parse(url);
			assert_eq!(find(&parsed), Some(site), "{url}");
			assert_eq!(api_url(site, &parsed).as_deref(), Some(expected), "{site}: {url}");
		}
	}

	#[test]
	fn api_url_declines_urls_without_path_segments() {
		for &(site, url, _) in CASES {
			let mut root = parse(url);
			root.set_path("/");
			root.set_query(None);
			root.set_fragment(None);
			assert!(api_url(site, &root).is_none(), "{site}: {root}");
		}
	}

	#[test]
	fn api_url_copies_scheme_and_drops_www_from_host_derived_endpoints() {
		for (url, site, expected) in [
			(
				"https://www.example.org/@alice/42",
				Site::Mastodon,
				"https://example.org/api/v1/statuses/42",
			),
			("http://example.org/@alice/42", Site::Mastodon, "http://example.org/api/v1/statuses/42"),
			("https://www.example.org/post/7", Site::Lemmy, "https://example.org/api/v3/post?id=7"),
			(
				"http://www.example.org/t/8",
				Site::Discourse,
				"http://example.org/t/8.json?include_raw=1",
			),
		] {
			let parsed = parse(url);
			assert_eq!(find(&parsed), Some(site), "{url}");
			assert_eq!(api_url(site, &parsed).as_deref(), Some(expected), "{url}");
		}
	}

	#[test]
	fn api_url_ignores_query_and_fragment_unless_the_endpoint_echoes_the_url() {
		for (url, site, expected) in [
			(
				"https://pubmed.ncbi.nlm.nih.gov/31452104/?term=x#abstract",
				Site::PubMed,
				"https://eutils.ncbi.nlm.nih.gov/entrez/eutils/esummary.fcgi?db=pubmed&id=31452104&retmode=json",
			),
			(
				"https://www.cisa.gov/known-exploited-vulnerabilities-catalog?field_cve=CVE-2021-44228",
				Site::CisaKev,
				"https://www.cisa.gov/sites/default/files/feeds/known_exploited_vulnerabilities.json",
			),
			(
				"https://vimeo.com/76979871?autoplay=1#t=30s",
				Site::Vimeo,
				"https://vimeo.com/api/oembed.json?url=https://vimeo.com/76979871?autoplay=1#t=30s",
			),
		] {
			let parsed = parse(url);
			assert_eq!(find(&parsed), Some(site), "{url}");
			assert_eq!(api_url(site, &parsed).as_deref(), Some(expected), "{url}");
		}
	}

	// Known over-matches, pinned as they are today. `site_matches` reads only the
	// path for the Mastodon row, so it claims any host with that shape. `render`
	// asks the catalog first, so its GET goes out even when no dedicated scraper
	// owns the page (YouTube handles videos only). A fix changes these assertions
	// in the same commit.
	#[test]
	fn path_rules_claim_other_hosts_today() {
		for (url, endpoint) in [
			(
				"https://www.youtube.com/@ExampleChannel",
				"https://youtube.com/api/v1/statuses/@ExampleChannel",
			),
			("https://stackoverflow.com/users/1/ada", "https://stackoverflow.com/api/v1/statuses/ada"),
			("https://medium.com/@ada/post-title", "https://medium.com/api/v1/statuses/post-title"),
		] {
			let parsed = parse(url);
			assert_eq!(find(&parsed), Some(Site::Mastodon), "{url}");
			assert_eq!(api_url(Site::Mastodon, &parsed).as_deref(), Some(endpoint), "{url}");
		}
	}
}
