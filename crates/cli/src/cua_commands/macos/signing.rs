use super::*;

const SIGN: &str = "/usr/bin/codesign";

fn identity_hash(list: &str, requested: &str) -> Result<String> {
    let requested = requested.trim();
    ensure!(
        !requested.is_empty() && requested != "-",
        "expected a fixed signing identity"
    );
    let mut matches = list.lines().filter_map(|line| {
        let (index, rest) = line.trim().split_once(')')?;
        index.parse::<usize>().ok()?;
        let (hash, name) = rest.trim().split_once(char::is_whitespace)?;
        let name = name.trim().strip_prefix('"')?.strip_suffix('"')?;
        (hash.len() == 40
            && hash.bytes().all(|c| c.is_ascii_hexdigit())
            && (name == requested || hash.eq_ignore_ascii_case(requested)))
        .then_some(hash)
    });
    let hash = matches
        .next()
        .context("no valid signing identity with a private key found; check the login keychain")?;
    ensure!(
        matches.next().is_none(),
        "ambiguous signing identity; specify a unique certificate SHA-1"
    );
    Ok(hash.to_ascii_uppercase())
}

async fn require(sys: &impl System, app: &str, requirement: &str) -> Result<()> {
    // Leading '=' selects inline requirement text, never a file or shell command.
    checked(
        sys,
        SIGN,
        &[
            "--verify",
            "--strict",
            "-R",
            &format!("={requirement}"),
            app,
        ],
    )
    .await?;
    Ok(())
}

// Read-only verification does not require the signing key or query the keychain.
pub(super) async fn verify_bundle(sys: &impl System, app: &Path) -> Result<String> {
    let info: Value = plist::from_file(app.join("Contents/Info.plist"))?;
    ensure!(
        info["CFBundleIdentifier"] == LABEL
            && info["CFBundleExecutable"] == EXEC
            && info["CFBundlePackageType"] == "APPL",
        "unexpected Helper bundle identity"
    );
    let path = text(app)?;
    checked(sys, SIGN, &["--verify", "--strict", path])
        .await
        .context("Helper signature verification failed")?;
    let display = checked(sys, SIGN, &["-d", "-r-", "--verbose=4", path]).await?;
    let identifiers = display
        .lines()
        .filter_map(|l| l.strip_prefix("Identifier="));
    ensure!(identifiers.eq([LABEL]), "unexpected code identifier");
    Ok(display)
}

// Returns the previous DR only for a certificate-backed signature. Security's
// requirement evaluator checks the embedded leaf certificate, not its display name.
async fn verify(sys: &impl System, app: &Path, key: Option<&str>) -> Result<Option<String>> {
    let display = verify_bundle(sys, app).await?;
    let path = text(app)?;
    if display.lines().any(|l| l == "Signature=adhoc") {
        ensure!(
            !display.lines().any(|l| l.starts_with("Authority=")),
            "ambiguous signature type"
        );
        return Ok(None);
    }
    let hash = key.context(
        "existing stable signature requires --signing-identity; refusing ad-hoc downgrade",
    )?;
    require(sys, path, &format!("certificate leaf = H\"{hash}\""))
        .await
        .context("Helper was not signed by the selected certificate; refusing identity change")?;
    // codesign prefixes an implicit (synthesized) DR with a comment marker.
    let mut requirements = display.lines().filter_map(|l| {
        l.strip_prefix("# ")
            .unwrap_or(l)
            .strip_prefix("designated => ")
    });
    let dr = requirements
        .next()
        .filter(|s| !s.trim().is_empty())
        .context("missing designated requirement")?;
    ensure!(
        requirements.next().is_none(),
        "ambiguous designated requirement"
    );
    Ok(Some(dr.to_owned()))
}

impl Paths {
    pub(super) async fn prepare(
        &self,
        sys: &impl System,
        source: &Path,
        requested: Option<&str>,
        app: &Path,
        agent: &Path,
    ) -> Result<()> {
        let key = match requested {
            Some(name) => {
                let list = checked(
                    sys,
                    "/usr/bin/security",
                    &["find-identity", "-v", "-p", "codesigning"],
                )
                .await
                .context("cannot query code-signing identities; check keychain availability")?;
                Some(identity_hash(&list, name)?)
            }
            None => None,
        };
        let old_dr = if self.app.try_exists()? {
            let dr = verify(sys, &self.app, key.as_deref()).await?;
            if dr.is_none() && key.is_some() {
                eprintln!("Migrating from ad-hoc to a fixed signing identity. macOS may require authorization again.");
            }
            dr
        } else {
            None
        };
        if key.is_none() {
            eprintln!("Using an ad-hoc signature. Replacing this Helper may require macOS authorization again.");
        }

        let contents = app.join("Contents");
        let binary = contents.join("MacOS").join(EXEC);
        fs::create_dir_all(binary.parent().unwrap())?;
        fs::copy(source, &binary)?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755))?;
        let info = contents.join("Info.plist");
        plist::to_file_xml(
            &info,
            &json!({
                "CFBundleDevelopmentRegion":"en", "CFBundleExecutable":EXEC,
                "CFBundleIdentifier":LABEL, "CFBundleInfoDictionaryVersion":"6.0",
                "CFBundleName":"DeepSeek Computer Use", "CFBundleDisplayName":"DeepSeek Computer Use",
                "CFBundlePackageType":"APPL", "CFBundleShortVersionString":env!("CARGO_PKG_VERSION"),
                "CFBundleVersion":"1", "LSUIElement":true,
                "NSAccessibilityUsageDescription":"DeepSeek Computer Use requires Accessibility permission to observe and operate desktop applications.",
                "NSScreenCaptureUsageDescription":"DeepSeek Computer Use requires Screen Recording permission to capture application windows.",
                "NSAppleEventsUsageDescription":"DeepSeek Computer Use opens addresses in browser windows without bringing them to the front."
            }),
        )?;
        plist::to_file_xml(agent, &self.agent_plist()?)?;
        for file in [info.as_path(), agent] {
            checked(sys, "/usr/bin/plutil", &["-lint", text(file)?]).await?;
        }
        self.validate_agent(agent)?;
        // The bundle contains one executable and no nested code.
        let signer = key.as_deref().unwrap_or("-");
        checked(sys, SIGN, &["--force", "--sign", signer, "--identifier", LABEL, text(app)?])
            .await
            .context("cannot sign candidate; check private key access and whether the SSH keychain is locked")?;
        let signed = verify(sys, app, key.as_deref()).await?;
        ensure!(
            signed.is_some() == key.is_some(),
            "candidate signature type does not match the requested identity"
        );
        if let Some(dr) = old_dr {
            require(sys, text(app)?, &dr)
                .await
                .context("candidate fails the previous Helper's designated requirement")?;
        }
        Ok(())
    }
}
