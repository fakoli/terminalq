//! Optional server-side authentication for the explicitly selected loopback router.
use std::io::Read;
use std::path::Path;

const ERROR: &str =
    "Cannot use the private router key. Check the live endpoint and key file permissions.";

pub fn authorization(endpoint: &str) -> Result<Option<String>, &'static str> {
    let Some(file) = std::env::var_os("TERMINALQ_LIVE_ROUTER_KEY_FILE") else {
        return Ok(None);
    };
    if !terminalq_live::live_opt_in_from_env()
        || std::env::var("TERMINALQ_LIVE_ENDPOINT").as_deref() != Ok(endpoint)
        || terminalq_live::validate_loopback_endpoint(endpoint).is_err()
    {
        return Err(ERROR);
    }
    read_private_key(Path::new(&file)).map(Some)
}

pub(crate) fn read_private_key(path: &Path) -> Result<String, &'static str> {
    read_private_secret(path).map(|value| format!("Bearer {value}"))
}

pub(crate) fn read_private_secret(path: &Path) -> Result<String, &'static str> {
    crate::policy_guard::reject_global_env_path(path).map_err(|_| ERROR)?;
    crate::policy_guard::reject_global_env_path(&path.canonicalize().map_err(|_| ERROR)?)
        .map_err(|_| ERROR)?;
    let info = path.symlink_metadata().map_err(|_| ERROR)?;
    if !path.is_absolute() || !info.is_file() || info.len() > 4096 {
        return Err(ERROR);
    }
    let file = std::fs::File::open(path).map_err(|_| ERROR)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let current = file.metadata().map_err(|_| ERROR)?;
        if info.dev() != current.dev()
            || info.ino() != current.ino()
            || current.nlink() != 1
            || current.mode() & 0o077 != 0
        {
            return Err(ERROR);
        }
    }
    let mut input = String::new();
    file.take(4097)
        .read_to_string(&mut input)
        .map_err(|_| ERROR)?;
    let line = input.strip_suffix('\n').unwrap_or(&input);
    let value = line.strip_suffix('\r').unwrap_or(line);
    if input.len() > 4096 || value.is_empty() || !value.bytes().all(|c| c.is_ascii_graphic()) {
        return Err(ERROR);
    }
    Ok(value.to_owned())
}

pub(crate) fn chat_request(
    client: &reqwest::Client,
    endpoint: &str,
) -> Result<reqwest::RequestBuilder, &'static str> {
    terminalq_live::validate_loopback_endpoint(endpoint).map_err(|_| ERROR)?;
    let request = client.post(format!(
        "{}/v1/chat/completions",
        endpoint.trim_end_matches('/')
    ));
    Ok(match authorization(endpoint)? {
        Some(header) => {
            let mut value = reqwest::header::HeaderValue::from_str(&header).map_err(|_| ERROR)?;
            value.set_sensitive(true);
            request.header(reqwest::header::AUTHORIZATION, value)
        }
        None => request,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};

    #[test]
    fn accepts_one_private_line_and_rejects_shared_or_malformed_files() {
        let dir = std::env::temp_dir().join(crate::auth::random_token(16).unwrap());
        fs::create_dir(&dir).unwrap();
        let path = dir.join("private");
        let link = dir.join("link");
        let data = crate::auth::random_token(32).unwrap();
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        writeln!(file, "{data}").unwrap();
        assert!(read_private_key(&path).is_ok_and(|v| v == format!("Bearer {data}")));
        symlink(&path, &link).unwrap();
        assert!(read_private_key(&link).is_err());
        fs::hard_link(&path, dir.join("second")).unwrap();
        assert!(read_private_key(&path).is_err());
        fs::remove_file(dir.join("second")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(read_private_key(&path).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        for invalid in [
            String::new(),
            format!("{data}\n{data}"),
            format!(" {data}"),
            data.repeat(65),
        ] {
            fs::write(&path, invalid).unwrap();
            assert!(matches!(read_private_key(&path), Err(ERROR)));
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
