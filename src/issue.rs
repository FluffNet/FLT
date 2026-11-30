use crate::os::{self as io, File};
use alloc::{format, string::String, vec::Vec};

const LIMIT: usize = 64 * 1024;

pub fn banner(number: u16) -> Vec<u8> {
    let tty = format!("tty{number}");
    let uts = io::uname().unwrap_or([[0; 65]; 6]);
    let release = read("/etc/os-release")
        .or_else(|| read("/usr/lib/os-release"))
        .unwrap_or_default();
    let mut output = Vec::new();
    for path in ["/etc/issue", "/run/issue", "/usr/lib/issue"] {
        let Some(issue) = read(path) else { continue };
        expand(&issue, tty.as_bytes(), &uts, &release, &mut output);
        let directory = format!("{path}.d");
        if let Ok(dir) = File::open(&directory, io::DIRECTORY) {
            let mut names = Vec::<String>::new();
            let _ = dir.directory_entries(|name| {
                if name.ends_with(b".issue")
                    && let Ok(name) = core::str::from_utf8(name)
                {
                    names.push(name.into());
                }
            });
            names.sort_unstable();
            for name in names {
                if output.len() >= LIMIT {
                    break;
                }
                if let Some(issue) = read(&format!("{directory}/{name}")) {
                    expand(&issue, tty.as_bytes(), &uts, &release, &mut output);
                }
            }
        }
    }
    if !output.is_empty() && !output.ends_with(b"\n") {
        line_end(&mut output);
    }
    output
}

fn read(path: &str) -> Option<Vec<u8>> {
    let mut file = File::open(path, io::NONBLOCK).ok()?;
    let mut output = Vec::new();
    let mut buffer = [0; 4096];
    while output.len() < LIMIT {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(size) => output.extend_from_slice(&buffer[..size]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    Some(output)
}

fn expand(issue: &[u8], tty: &[u8], uts: &[[u8; 65]; 6], release: &[u8], out: &mut Vec<u8>) {
    let mut bytes = issue.iter();
    while out.len() < LIMIT
        && let Some(&byte) = bytes.next()
    {
        if byte == b'\n' {
            line_end(out);
            continue;
        }
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        let Some(&code) = bytes.next() else {
            out.push(b'\\');
            break;
        };
        match code {
            b'\\' => out.push(b'\\'),
            b'e' => out.push(27),
            b'l' => out.extend_from_slice(tty),
            b'S' => {
                let mut variable = b"PRETTY_NAME".as_slice();
                if let Some(braced) = bytes.as_slice().strip_prefix(b"{")
                    && let Some(end) = braced.iter().position(|&value| value == b'}')
                {
                    variable = &braced[..end];
                    bytes = braced[end + 1..].iter();
                }
                if let Some(value) = release_value(release, variable) {
                    out.extend(value);
                }
            }
            b's' | b'n' | b'r' | b'v' | b'm' | b'o' => {
                let index = b"snrvmo".iter().position(|&value| value == code).unwrap();
                out.extend(uts[index].iter().copied().take_while(|&value| value != 0));
            }
            _ => out.extend_from_slice(&[b'\\', code]),
        }
    }
}

fn release_value(release: &[u8], name: &[u8]) -> Option<Vec<u8>> {
    let value = release
        .split(|&byte| byte == b'\n')
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(b"="))?;
    let value = value.strip_suffix(b"\r").unwrap_or(value);
    if let Some(single) = value.strip_prefix(b"'").and_then(|v| v.strip_suffix(b"'")) {
        return Some(single.to_vec());
    }
    let value = value
        .strip_prefix(b"\"")
        .and_then(|v| v.strip_suffix(b"\""))
        .unwrap_or(value);
    let mut bytes = value.iter().copied().peekable();
    let mut result = Vec::new();
    while let Some(byte) = bytes.next() {
        if byte == b'\\' && matches!(bytes.peek(), Some(b'\\' | b'"' | b'$' | b'`')) {
            result.push(bytes.next().unwrap());
        } else {
            result.push(byte);
        }
    }
    Some(result)
}

fn line_end(out: &mut Vec<u8>) {
    if !out.ends_with(b"\r") {
        out.push(b'\r');
    }
    out.push(b'\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_desktop_and_server_banners() {
        let mut uts = [[0; 65]; 6];
        uts[1][..7].copy_from_slice(b"mac-fls");
        uts[2][..5].copy_from_slice(b"7.3.6");
        let mut output = Vec::new();
        expand(
            b"\\S{PRETTY_NAME} \\r (\\l)\n\n",
            b"tty2",
            &uts,
            b"NAME=Fluff\nPRETTY_NAME=\"Fluff Linux\"\n",
            &mut output,
        );
        assert_eq!(output, b"Fluff Linux 7.3.6 (tty2)\r\n\r\n");
        output.clear();
        expand(
            b"\\e[1;31mFluff Linux Server\\e[0m (\\l)\nKernel Version: \\r\nHostname: \\n\n",
            b"tty1",
            &uts,
            b"",
            &mut output,
        );
        assert_eq!(output, b"\x1b[1;31mFluff Linux Server\x1b[0m (tty1)\r\nKernel Version: 7.3.6\r\nHostname: mac-fls\r\n");
    }
}
