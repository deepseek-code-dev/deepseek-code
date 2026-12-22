//! Finds globally installed packages, and answers a failed Playwright import
//! with what this computer has, so that a script never needs to look first.
use super::*;

/// The global package directories of this Node.js executable.
pub(super) fn global_modules(program: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Some(directory) = program.parent() else {
        return found;
    };
    if cfg!(windows) {
        if let Some(data) = std::env::var_os("APPDATA") {
            found.push(Path::new(&data).join("npm").join("node_modules"));
        }
        found.push(directory.join("node_modules"));
    } else {
        if let Some(prefix) = directory.parent() {
            found.push(prefix.join("lib/node_modules"));
        }
        // Homebrew keeps the executable in its Cellar, the packages outside.
        let cellar = program.ancestors().find(|path| path.ends_with("Cellar"));
        if let Some(prefix) = cellar.and_then(Path::parent) {
            found.push(prefix.join("lib/node_modules"));
        }
    }
    found.retain(|path| path.is_dir());
    found
}

/// A local Chrome, or the newest Chromium that Playwright downloaded earlier.
fn browser() -> Option<PathBuf> {
    crate::tools::web_playwright::detect_local_chrome().or_else(|| {
        let cache = dirs::home_dir()?.join(".cache/ms-playwright");
        let mut builds: Vec<(u32, PathBuf)> = std::fs::read_dir(cache)
            .ok()?
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let build = name.to_str()?.strip_prefix("chromium-")?.parse().ok()?;
                ["chrome-linux", "chrome-linux64"]
                    .map(|folder| entry.path().join(folder).join("chrome"))
                    .into_iter()
                    .find(|path| path.is_file())
                    .map(|path| (build, path))
            })
            .collect();
        builds.sort();
        builds.pop().map(|(_, path)| path)
    })
}

/// What to do after `stderr` reported that Playwright could not be loaded.
pub(super) fn hint(stderr: &str, global: &[PathBuf]) -> Option<String> {
    let missing = |kind: &str, name: &str| stderr.contains(&format!("Cannot find {kind} '{name}'"));
    let names = ["playwright-core", "playwright", "@playwright/test"];
    if !names
        .iter()
        .any(|name| missing("module", name) || missing("package", name))
    {
        return None;
    }
    let installed = names
        .iter()
        .find(|name| global.iter().any(|root| root.join(name).is_dir()));
    let mut text = match installed {
        Some(name) => format!("`{name}` is installed globally: load it with `require('{name}')`. An `import` does not find global packages."),
        None => "Run `npm i -g playwright-core` once in Bash, then run the script again with `require('playwright-core')`. If it is still not found, pass the output of `npm root -g` as `NODE_PATH` in `env`.".to_owned(),
    };
    match browser() {
        Some(path) => text.push_str(&format!(
            " No browser download is needed: pass `executablePath: {}` to `chromium.launch`.",
            json!(path.to_string_lossy())
        )),
        None => {
            text.push_str(" No Chrome was found: also run `npx playwright-core install chromium`.")
        }
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_missing_playwright_gets_a_hint() {
        let root = tempfile::tempdir().unwrap();
        let global = [root.path().to_path_buf()];
        for error in [
            "Error: Cannot find module 'playwright-core'\nRequire stack:",
            "Error [ERR_MODULE_NOT_FOUND]: Cannot find package 'playwright' imported from /x.mjs",
        ] {
            let hint = hint(error, &global).unwrap();
            assert!(hint.contains("npm i -g playwright-core"), "{hint}");
        }
        assert_eq!(hint("Error: Cannot find module 'express'", &global), None);
        assert_eq!(
            hint("playwright-core: Timeout 30000ms exceeded", &global),
            None
        );

        std::fs::create_dir(root.path().join("playwright-core")).unwrap();
        let hint = hint("Cannot find module 'playwright'", &global).unwrap();
        assert!(
            hint.contains("`require('playwright-core')`") && !hint.contains("npm i"),
            "{hint}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn global_packages_are_found_next_to_node() {
        let root = tempfile::tempdir().unwrap();
        let prefix = root.path();
        assert!(global_modules(&prefix.join("bin/node")).is_empty());
        std::fs::create_dir_all(prefix.join("lib/node_modules")).unwrap();
        let expected = [prefix.join("lib/node_modules")];
        assert_eq!(global_modules(&prefix.join("bin/node")), expected);
        let brew = prefix.join("Cellar/node/26.1.0/bin/node");
        assert_eq!(global_modules(&brew), expected);
    }
}
