use std::{env, fs, path::PathBuf};

use databake::{Bake, CrateEnv, quote};

mod settings {
    use databake::Bake;
    macro_rules! settings_type {
        (resource $($item:tt)*) => { settings_type! { $($item)* } };
        ($(#[$attribute:meta])* pub $kind:ident $name:ident { $($body:tt)* }) => {
            $(#[$attribute])*
            #[derive(Bake)]
            #[databake(path = crate::settings)]
            #[serde(deny_unknown_fields)]
            pub $kind $name { $($body)* }
        };
    }
    macro_rules! rendering_enum {
        ($remote:literal, $($path:ident)::+, enum $name:ident as $adapter:ident { $($variant:ident),* $(,)? }) => {
            #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Bake)]
            #[databake(path = $($path)::+)]
            pub enum $name { $($variant),* }
            type $adapter = $name;
        };
    }
    include!("src/settings/model.rs");
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo::rerun-if-changed=oscili.toml");
    println!("cargo::rerun-if-changed=src/settings/model.rs");
    let manifest =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").ok_or("Missing manifest directory")?);
    let source = fs::read_to_string(manifest.join("oscili.toml"))
        .map_err(|error| format!("Cannot read the built-in defaults from oscili.toml: {error}"))?;
    let settings: settings::VisualSettings = toml::from_str(&source)
        .map_err(|error| format!("Invalid built-in defaults in oscili.toml: {error}"))?;
    settings::validate(&settings)
        .map_err(|error| format!("Invalid built-in defaults in oscili.toml: {error}"))?;
    let defaults = settings.bake(&CrateEnv::default());
    let output = PathBuf::from(env::var_os("OUT_DIR").ok_or("Missing build output directory")?)
        .join("settings_defaults.rs");
    fs::write(
        output,
        quote! { const DEFAULT_SETTINGS: VisualSettings = #defaults; }.to_string(),
    )?;
    Ok(())
}
