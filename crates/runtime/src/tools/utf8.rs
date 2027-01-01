use std::borrow::Cow;
use std::path::Path;
#[cfg(test)]
use std::{fs, io};

/// Windows PowerShell 5.1 needs a BOM to recognize UTF-8 script source with -File.
pub(super) fn encode_utf8(path: &Path, content: &str) -> String {
    let powershell_script = cfg!(windows)
        && path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.eq_ignore_ascii_case("ps1"))
            .unwrap_or(false);
    if powershell_script && !content.starts_with('\u{feff}') {
        format!("\u{feff}{content}")
    } else {
        content.to_string()
    }
}

#[cfg(test)]
fn write_utf8(path: &Path, content: &str) -> io::Result<usize> {
    let encoded = encode_utf8(path, content);
    fs::write(path, encoded.as_bytes())?;
    Ok(encoded.len())
}

/// File cmdlets and redirected console output must agree on UTF-8.
/// Prefixes a PowerShell command so it reads and writes UTF-8 explicitly.
/// Windows PowerShell 5.1 otherwise reads files and pipes in the ANSI code page.
pub fn powershell_command(command: &str) -> String {
    format!("$OutputEncoding = [System.Text.UTF8Encoding]::new($false); [Console]::InputEncoding = $OutputEncoding; [Console]::OutputEncoding = $OutputEncoding; $PSDefaultParameterValues['*:Encoding'] = 'utf8';\n{command}")
}

pub(crate) fn cmd_command(command: &str) -> String {
    format!("chcp 65001 >nul & {command}")
}

/// Text of a program's output. Everything is expected to be UTF-8; on Windows
/// many native programs write the system code page (GBK on a Chinese system)
/// whatever `chcp` says, and replacing those bytes would lose the message.
pub(crate) fn decode_output(bytes: &[u8]) -> Cow<'_, str> {
    static FALLBACK: std::sync::LazyLock<Option<&'static encoding_rs::Encoding>> =
        std::sync::LazyLock::new(system_encoding);
    decode_with(bytes, *FALLBACK)
}

#[cfg(windows)]
fn system_encoding() -> Option<&'static encoding_rs::Encoding> {
    use windows::Win32::Globalization::{GetACP, GetOEMCP};
    // SAFETY: both calls take no arguments and only read the system locale.
    let pages = unsafe { [GetOEMCP(), GetACP()] };
    pages.into_iter().find_map(code_page)
}

#[cfg(not(windows))]
fn system_encoding() -> Option<&'static encoding_rs::Encoding> {
    None
}

/// Only code pages whose text can be told from damaged UTF-8 or that no Western
/// system uses: a Windows-1252 fallback would turn any stray byte into a letter.
#[cfg(any(windows, test))]
fn code_page(page: u32) -> Option<&'static encoding_rs::Encoding> {
    match page {
        866 => Some(encoding_rs::IBM866),
        874 => Some(encoding_rs::WINDOWS_874),
        932 => Some(encoding_rs::SHIFT_JIS),
        936 => Some(encoding_rs::GBK),
        949 => Some(encoding_rs::EUC_KR),
        950 => Some(encoding_rs::BIG5),
        54936 => Some(encoding_rs::GB18030),
        _ => None,
    }
}

/// Decodes line by line, because one command's output can hold lines of several
/// programs. No supported code page uses the newline byte inside a character.
fn decode_with<'a>(
    bytes: &'a [u8],
    fallback: Option<&'static encoding_rs::Encoding>,
) -> Cow<'a, str> {
    let Some(fallback) = fallback.filter(|_| std::str::from_utf8(bytes).is_err()) else {
        return String::from_utf8_lossy(bytes);
    };
    let mut text = String::with_capacity(bytes.len() * 3 / 2);
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        let utf8 = match std::str::from_utf8(line) {
            Ok(_) => true,
            // Cut in the middle of a character, or UTF-8 text with a damaged
            // byte: three-byte characters do not occur in front of it by chance.
            Err(error) => {
                error.error_len().is_none()
                    || std::str::from_utf8(&line[..error.valid_up_to()])
                        .is_ok_and(|valid| valid.chars().any(|c| c.len_utf8() > 2))
            }
        };
        if !utf8 {
            let (decoded, damaged) = fallback.decode_without_bom_handling(line);
            if !damaged {
                text.push_str(&decoded);
                continue;
            }
        }
        text.push_str(&String::from_utf8_lossy(line));
    }
    Cow::Owned(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_in_the_system_code_page_stays_readable() {
        let gbk = code_page(936);
        let (refused, _, _) = encoding_rs::GBK.encode("拒绝访问。\r\n");
        let mut mixed = "编译 ok\n".as_bytes().to_vec();
        mixed.extend_from_slice(&refused);
        mixed.extend_from_slice("完成\n".as_bytes());
        assert_eq!(decode_with(&mixed, gbk), "编译 ok\n拒绝访问。\r\n完成\n");
        // Without a known code page the bytes are replaced as before.
        assert_eq!(decode_with(&mixed, None), String::from_utf8_lossy(&mixed));
        assert!(code_page(437).is_none() && code_page(65001).is_none());
        // Damaged or cut UTF-8 is never taken for the code page.
        for damaged in [&b"\xe4\xb8\xad\xe6\x96\xff\n"[..], b"abc \xe4\xb8"] {
            assert_eq!(decode_with(damaged, gbk), String::from_utf8_lossy(damaged));
        }
        // Bytes that fit neither are replaced.
        assert_eq!(decode_with(b"\xff\xff\n", gbk), "\u{fffd}\u{fffd}\n");
        assert!(matches!(decode_with("中文".as_bytes(), gbk), Cow::Borrowed(_)));
    }

    #[cfg(windows)]
    use std::os::windows::process::CommandExt;

    #[test]
    fn powershell_prefix_reads_utf8_files_without_a_bom() {
        // Runs wherever PowerShell 7 is installed; Windows PowerShell has its own test below.
        let Some(pwsh) = deepseek_code_foundation::executable::find_on_path("pwsh") else {
            return;
        };
        let path = std::env::temp_dir().join(format!("claude-ps-utf8-{}.txt", std::process::id()));
        fs::write(&path, "物理内存\n").unwrap();
        let script = powershell_command(&format!("Get-Content -LiteralPath '{}'", path.display()));
        assert!(script.contains("$PSDefaultParameterValues['*:Encoding'] = 'utf8'"));
        let output = std::process::Command::new(pwsh)
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .env("DOTNET_SYSTEM_GLOBALIZATION_INVARIANT", "1")
            .output()
            .unwrap();
        fs::remove_file(&path).ok();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), "物理内存");
    }

    #[test]
    fn ordinary_files_remain_utf8_without_a_bom() {
        let path = std::env::temp_dir().join(format!("claude-utf8-{}.txt", std::process::id()));
        let text = "提交使用率\n";
        assert_eq!(write_utf8(&path, text).unwrap(), text.len());
        assert_eq!(fs::read(&path).unwrap(), text.as_bytes());
        fs::remove_file(path).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_powershell_reads_chinese_scripts_and_file_content_as_utf8() {
        let directory =
            std::env::temp_dir().join(format!("claude powershell utf8 {}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let script = directory.join("脚本.PS1");
        let data = directory.join("输入.txt");
        write_utf8(&data, "物理内存").unwrap();
        let source = "param([string]$InputPath)\n'提交使用率'\nGet-Content -LiteralPath $InputPath -Encoding UTF8\n[Console]::Error.WriteLine('错误输出')";
        write_utf8(&script, source).unwrap();
        let once = fs::read(&script).unwrap();
        assert!(once.starts_with(&[0xef, 0xbb, 0xbf]));
        write_utf8(&script, &fs::read_to_string(&script).unwrap()).unwrap();
        assert_eq!(fs::read(&script).unwrap(), once);
        let command =
            powershell_command("& $args[0] -InputPath $args[1]; Get-Content -LiteralPath $args[1]");
        let output = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
            ])
            .arg(
                command
                    .replace("$args[0]", &format!("'{}'", script.display()))
                    .replace("$args[1]", &format!("'{}'", data.display())),
            )
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8(output.stdout)
                .unwrap()
                .replace("\r\n", "\n"),
            "提交使用率\n物理内存\n物理内存\n"
        );
        assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), "错误输出");
        // Cover the cmd -> powershell -File path used by existing conversations.
        let output = std::process::Command::new("cmd.exe")
            .args(["/D", "/S", "/C"])
            .raw_arg(format!("\"{}\"", cmd_command(&format!("powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"{}\" -InputPath \"{}\"", script.display(), data.display()))))
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        // -File uses the BOM for source and explicit UTF8 for the data file.
        assert_eq!(
            String::from_utf8(output.stdout)
                .unwrap()
                .replace("\r\n", "\n"),
            "提交使用率\n物理内存\n"
        );
        assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), "错误输出");
        fs::remove_file(script).unwrap();
        fs::remove_file(data).unwrap();
        fs::remove_dir(directory).unwrap();
    }
}
