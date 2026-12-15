//! The Python manifest schema accepts the array setting kind, and the real
//! first-party manifests that use it build `omp.packages.SettingSchema`.
//!
//! `omp.packages.SettingSchema` validates the same `settings` table the host
//! reads from `omp.toml`. An array setting takes a list default; a list default
//! on any other kind, or a scalar default on an array, is refused.

use std::ffi::CString;

use omp_py::Engine;

const SCRIPT: &str = r#"
import tomllib

from omp._errors import ManifestError
from omp.packages import SettingSchema

def settings_of(extension):
    with open("@EXTENSIONS@/" + extension + "/omp.toml", "rb") as handle:
        manifest = tomllib.load(handle)
    return {key: SettingSchema(**value) for key, value in manifest["settings"].items()}

areas = settings_of("pr-review")["areas"]
assert areas.type == "array", areas.type
assert [item["area"] for item in areas.default] == [
    "correctness",
    "security",
    "maintainability",
], areas.default

tips = settings_of("welcome-chrome")["tips"]
assert tips.type == "array", tips.type
assert len(tips.default) == 3, tips.default

assert SettingSchema(type="array").default is None

for refused in (
    {"type": "array", "default": "not a list"},
    {"type": "string", "default": ["not", "a", "string"]},
):
    try:
        SettingSchema(**refused)
    except ManifestError:
        pass
    else:
        raise AssertionError(f"SettingSchema accepted {refused!r}")
"#;

#[test]
fn the_array_setting_kind_validates_and_the_first_party_array_settings_build() {
	let extensions = format!("{}/../../extensions", env!("CARGO_MANIFEST_DIR"));
	let script =
		CString::new(SCRIPT.replace("@EXTENSIONS@", &extensions)).expect("script has no NUL byte");
	let engine = Engine::builder().init().expect("embedded Python boots");
	engine
		.attach(|py| py.run(script.as_c_str(), None, None))
		.unwrap_or_else(|error| {
			panic!("the array setting kind and its first-party manifests validate: {error}")
		});
}
