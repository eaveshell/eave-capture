//! What runs on a saved file: the user's commands (`open`, `editor`, `reveal`), and the file
//! manager's `ShowItems` when there's no `reveal`.

use std::path::Path;

use eave_api::Task;

/// `template` as a program and its arguments, the file in place of each `{}`. A shell runs it, so
/// the template can be any command line, and the file goes in as one argument (`"$1"`), so no name
/// is taken apart or run. A `{}` the template already quotes (`"{}"`, `'{}'`) is taken whole.
pub fn command(template: &str, file: &Path) -> (String, Vec<String>) {
    let script = template
        .replace("\"{}\"", "{}")
        .replace("'{}'", "{}")
        .replace("{}", "\"$1\"");
    let file = file.to_string_lossy().into_owned();
    ("sh".into(), vec!["-c".into(), script, "sh".into(), file])
}

/// Runs `program`, without waiting for it in `update`, and reaps it when it ends.
pub fn run<M: Send + 'static>(program: String, arguments: Vec<String>) -> Task<M> {
    Task::future(async move {
        match tokio::process::Command::new(&program)
            .args(&arguments)
            .spawn()
        {
            Ok(mut child) => {
                if let Err(error) = child.wait().await {
                    eprintln!("eave-capture: lost track of {program}: {error}");
                }
            }
            Err(error) => eprintln!("eave-capture: can't run {program}: {error}"),
        }
    })
    .discard()
}

/// Asks the file manager to show `file` in its folder, over the session bus.
pub fn show_in_folder<M: Send + 'static>(file: &Path) -> Task<M> {
    let uri = uri(file);
    Task::future(async move {
        let shown = async {
            let connection = eave_dbus::session().await?;
            connection
                .call_method(
                    Some("org.freedesktop.FileManager1"),
                    "/org/freedesktop/FileManager1",
                    Some("org.freedesktop.FileManager1"),
                    "ShowItems",
                    &(vec![uri.as_str()], ""),
                )
                .await?;
            eave_dbus::zbus::Result::Ok(())
        };
        if let Err(error) = shown.await {
            eprintln!("eave-capture: can't show the file in its folder: {error}");
        }
    })
    .discard()
}

/// `file` as a `file://` URI, its bytes escaped where a URI can't hold them.
fn uri(file: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &byte in file.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_get_the_file_as_one_argument() {
        let file = Path::new("/home/me/my shots/it's \"$HOME\" `x`.png");
        let (program, arguments) = command("kitty -o confirm_os_window_close=0 yazi {}", file);
        assert_eq!(program, "sh");
        assert_eq!(
            arguments,
            [
                "-c",
                "kitty -o confirm_os_window_close=0 yazi \"$1\"",
                "sh",
                "/home/me/my shots/it's \"$HOME\" `x`.png",
            ]
        );

        // The shell hands the file over whole, as it is, however the template quotes it.
        for template in ["printf %s {}", "printf %s \"{}\"", "printf %s '{}'"] {
            let (program, arguments) = command(template, file);
            assert_eq!(arguments[1], "printf %s \"$1\"", "{template}");
            let output = std::process::Command::new(program)
                .args(&arguments)
                .output()
                .unwrap();
            assert_eq!(
                output.stdout,
                file.as_os_str().as_encoded_bytes(),
                "{template}"
            );
        }
    }

    #[test]
    fn a_file_becomes_an_escaped_uri() {
        assert_eq!(
            uri(Path::new("/home/me/my shots/ü.png")),
            "file:///home/me/my%20shots/%C3%BC.png"
        );
    }
}
