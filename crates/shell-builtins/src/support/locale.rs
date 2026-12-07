//! The shell's locale, as the utility builtins see it (ICU-free subset).
//!
//! Locale categories are read per invocation from the *shell's* environment
//! (`LC_ALL`, then the category, then `LANG`), not from the host process
//! environment, so `LC_ALL=C fold` at the prompt is honoured. Nothing here
//! calls `setlocale`, which would change the C locale of the whole host
//! process; loadability is probed with `newlocale`/`freelocale`.
//!
//! Ported from OMPv1 `pi-builtins` `locale.rs` (pinned `c308970263`),
//! keeping only what the ICU-free builtins need: `shell_locale`,
//! `codeset_is_utf8`, `ctype_is_utf8` and `locale_loadable`.
//!
//! Deliberately NOT ported here: `parse_locale_name` (BCP 47 parsing through
//! `icu_locale_core`), the collator cache and `collation_locale_failed` (ICU
//! `icu_collator`), and `NumericSymbols`/`numeric_symbols` (`icu_decimal`).
//! The workspace has no `icu_*` crates and must not gain any; the slice that
//! ports `sort`, `comm` or `du`/`df`/`date` numerics ports those items with
//! its own dependency decision.

use crate::host::Host;

/// The shell's value for locale category `category` (`"LC_CTYPE"`, …):
/// `LC_ALL`, then the category, then `LANG`, with empty values treated as
/// unset (POSIX). `None` means the C locale.
pub(crate) fn shell_locale<'h>(host: &'h Host, category: &str) -> Option<&'h str> {
	["LC_ALL", category, "LANG"]
		.into_iter()
		.find_map(|key| host.var(key).filter(|value| !value.is_empty()))
}

/// Whether a `language_TERRITORY[.codeset][@modifier]` name has a UTF-8
/// codeset (`C.UTF-8` included).
pub(crate) fn codeset_is_utf8(name: &str) -> bool {
	name.split(['.', '@']).nth(1).is_some_and(|codeset| {
		codeset.eq_ignore_ascii_case("utf-8") || codeset.eq_ignore_ascii_case("utf8")
	})
}

/// Whether the shell's `LC_CTYPE` is a UTF-8 locale the system can load: the
/// multibyte character rules GNU utilities switch on after `setlocale`.
pub(crate) fn ctype_is_utf8(host: &Host) -> bool {
	let Some(name) = shell_locale(host, "LC_CTYPE") else {
		return false;
	};
	locale_loadable(name, libc::LC_CTYPE_MASK) && codeset_is_utf8(name)
}

/// Whether the system can load `locale` for the categories in `mask`, probed
/// with `newlocale` rather than `setlocale`, which would change the C locale
/// of the whole host process.
pub(crate) fn locale_loadable(locale: &str, mask: libc::c_int) -> bool {
	let Ok(locale) = std::ffi::CString::new(locale) else {
		return false;
	};
	// SAFETY: `locale` is a valid NUL-terminated string; a non-null result is
	// a fresh locale object owned here and freed immediately.
	unsafe {
		let handle = libc::newlocale(mask, locale.as_ptr(), std::ptr::null_mut());
		if handle.is_null() {
			return false;
		}
		libc::freelocale(handle);
	}
	true
}

#[cfg(test)]
mod tests {
	use super::*;

	fn host_with(vars: &[(&str, &str)]) -> Host {
		let (mut host, _) = Host::for_test("test", "", "/");
		for (key, value) in vars {
			host.set_test_var(key, value);
		}
		host
	}

	#[test]
	fn shell_locale_prefers_lc_all_then_category_then_lang() {
		let host =
			host_with(&[("LANG", "de_DE.UTF-8"), ("LC_CTYPE", "fr_FR.UTF-8"), ("LC_ALL", "C")]);
		assert_eq!(shell_locale(&host, "LC_CTYPE"), Some("C"));

		let host = host_with(&[("LANG", "de_DE.UTF-8"), ("LC_CTYPE", "fr_FR.UTF-8")]);
		assert_eq!(shell_locale(&host, "LC_CTYPE"), Some("fr_FR.UTF-8"));

		let host = host_with(&[("LANG", "de_DE.UTF-8")]);
		assert_eq!(shell_locale(&host, "LC_CTYPE"), Some("de_DE.UTF-8"));
	}

	#[test]
	fn shell_locale_only_reads_the_requested_category_below_lc_all() {
		let host = host_with(&[("LC_COLLATE", "sv_SE.UTF-8")]);
		assert_eq!(shell_locale(&host, "LC_CTYPE"), None);
		assert_eq!(shell_locale(&host, "LC_COLLATE"), Some("sv_SE.UTF-8"));
	}

	#[test]
	fn shell_locale_treats_empty_values_as_unset() {
		let host = host_with(&[("LC_ALL", ""), ("LC_CTYPE", "fr_FR.UTF-8"), ("LANG", "de_DE.UTF-8")]);
		assert_eq!(shell_locale(&host, "LC_CTYPE"), Some("fr_FR.UTF-8"));

		let host = host_with(&[("LC_ALL", ""), ("LC_CTYPE", ""), ("LANG", "de_DE.UTF-8")]);
		assert_eq!(shell_locale(&host, "LC_CTYPE"), Some("de_DE.UTF-8"));

		let host = host_with(&[("LC_ALL", ""), ("LC_CTYPE", ""), ("LANG", "")]);
		assert_eq!(shell_locale(&host, "LC_CTYPE"), None);
	}

	#[test]
	fn shell_locale_is_none_when_nothing_is_set() {
		let host = host_with(&[]);
		assert_eq!(shell_locale(&host, "LC_CTYPE"), None);
	}

	#[test]
	fn codeset_is_utf8_recognises_utf8_spellings_only() {
		assert!(codeset_is_utf8("C.UTF-8"));
		assert!(codeset_is_utf8("en_US.utf8"));
		assert!(codeset_is_utf8("en_US.UTF-8@modifier"));
		assert!(codeset_is_utf8("de_DE.UTF8"));
		assert!(!codeset_is_utf8("C"));
		assert!(!codeset_is_utf8("POSIX"));
		assert!(!codeset_is_utf8("de_DE@euro"));
		assert!(!codeset_is_utf8("en_US.ISO-8859-1"));
		assert!(!codeset_is_utf8("en_US.UTF-16"));
	}

	#[test]
	fn ctype_is_utf8_is_false_for_the_c_locale_and_unset_variables() {
		assert!(!ctype_is_utf8(&host_with(&[("LC_ALL", "C")])));
		assert!(!ctype_is_utf8(&host_with(&[("LC_CTYPE", "POSIX")])));
		assert!(!ctype_is_utf8(&host_with(&[])));
	}

	#[test]
	fn locale_loadable_accepts_c_and_rejects_unknown_names() {
		assert!(locale_loadable("C", libc::LC_CTYPE_MASK));
		assert!(!locale_loadable("xx_NOSUCH_LOCALE.UTF-8", libc::LC_CTYPE_MASK));
		assert!(!locale_loadable("C\0x", libc::LC_CTYPE_MASK));
	}
}
