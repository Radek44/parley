//! The one-line installer and the release workflow. Nothing here touches the network: `curl`
//! and `uname` are stand-ins, and the installer sees only the tools listed in `Download::new`.
#![cfg(unix)]

mod common;
#[allow(unused_imports)]
use common::*;
use std::path::PathBuf;
use std::process::Output;

const NEW_PROGRAM: &str = "#!/bin/sh\necho 'parley 9.9.9 (new)'\n";
const OLD_PROGRAM: &str = "#!/bin/sh\necho 'parley 1.0.0 (old)'\n";
const LINUX: &str = "x86_64-unknown-linux-musl";
const MAC: &str = "aarch64-apple-darwin";

fn repo_file(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(path)
}

/// Written by a child process, so that no test thread ever holds a program open for writing
/// while another one starts it ("Text file busy" on Linux).
fn write_program(path: &Path, body: &str) {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(body.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
}

fn find_tool(name: &str) -> Option<PathBuf> {
    ["/usr/bin", "/bin", "/sbin", "/usr/sbin"]
        .iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|path| path.exists())
}

/// A pretend release (`v9.9.9`) and a pretend machine to install it on.
struct Download {
    tmp: TempDir,
    shell: &'static str,
    on_path: bool,
    /// Added to PATH as it is, for other spellings of the install folder.
    path_entry: Option<PathBuf>,
    install_dir: Option<PathBuf>,
    version: Option<&'static str>,
}

impl Download {
    fn new(os: &str, arch: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        for dir in ["home", "files", "tools", "tmp", "pack"] {
            std::fs::create_dir(tmp.path().join(dir)).unwrap();
        }
        let this = Self {
            tmp,
            shell: "/bin/zsh",
            on_path: false,
            path_entry: None,
            install_dir: None,
            version: None,
        };
        for tool in [
            "awk", "cat", "chmod", "dirname", "gzip", "head", "ls", "mkdir", "mktemp", "mv", "rm",
            "sed", "tar",
        ] {
            this.add_tool(tool);
        }
        this.stub(
            "uname",
            &format!("case \"$1\" in -s) echo '{os}' ;; -m) echo '{arch}' ;; esac"),
        );
        let files = this.path("files");
        this.stub(
            "curl",
            &format!(
                r#"out=
url=
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift ;;
    http*) url="$1" ;;
  esac
  shift
done
echo "$url" >> '{log}'
file="{files}/${{url##*/}}"
if [ ! -f "$file" ]; then echo 'curl: (22) The requested URL returned error: 404' >&2; exit 22; fi
if [ -n "$out" ]; then cat "$file" > "$out"; else cat "$file"; fi"#,
                log = this.path("urls").display(),
                files = files.display()
            ),
        );
        let checksum_tool = ["sha256sum", "shasum"]
            .into_iter()
            .find(|name| find_tool(name).is_some())
            .expect("sha256sum or shasum");
        this.add_tool(checksum_tool);

        std::fs::write(files.join("latest"), "{\n  \"tag_name\": \"v9.9.9\"\n}\n").unwrap();
        this.pack(NEW_PROGRAM);
        this
    }

    fn mac() -> Self {
        Self::new("Darwin", "arm64")
    }

    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    fn bin_dir(&self) -> PathBuf {
        self.path("home/.local/bin")
    }

    fn stub(&self, name: &str, body: &str) {
        write_program(
            &self.path("tools").join(name),
            &format!("#!/bin/sh\n{body}\n"),
        );
    }

    fn add_tool(&self, name: &str) {
        let real = find_tool(name).unwrap_or_else(|| panic!("{name} not found"));
        if name == "shasum" {
            // A Perl script that finds its versioned twin through its own path.
            self.stub(name, &format!("exec '{}' \"$@\"", real.display()));
        } else {
            std::os::unix::fs::symlink(real, self.path("tools").join(name)).unwrap();
        }
    }

    fn remove_checksum_tools(&self) {
        for name in ["sha256sum", "shasum"] {
            let _ = std::fs::remove_file(self.path("tools").join(name));
        }
    }

    /// Packs `program` for both systems and writes matching checksums.
    fn pack(&self, program: &str) {
        write_program(&self.path("pack/parley"), program);
        let mut sums = String::new();
        for target in [MAC, LINUX] {
            let name = format!("parley-v9.9.9-{target}.tar.gz");
            let archive = self.path("files").join(&name);
            let status = Command::new("tar")
                .env("COPYFILE_DISABLE", "1")
                .arg("-C")
                .arg(self.path("pack"))
                .arg("-czf")
                .arg(&archive)
                .arg("parley")
                .status()
                .unwrap();
            assert!(status.success());
            use sha2::Digest;
            let hash = hex::encode(sha2::Sha256::digest(std::fs::read(&archive).unwrap()));
            sums.push_str(&format!("{hash}  {name}\n"));
        }
        self.write_sums(&sums);
    }

    fn write_sums(&self, sums: &str) {
        std::fs::write(self.path("files/SHA256SUMS.txt"), sums).unwrap();
    }

    fn put_old_program(&self) {
        std::fs::create_dir_all(self.bin_dir()).unwrap();
        write_program(&self.bin_dir().join("parley"), OLD_PROGRAM);
    }

    fn run(&self) -> Output {
        self.run_script(&std::fs::read_to_string(repo_file("scripts/install.sh")).unwrap())
    }

    /// Runs the script the way `curl … | sh` does: from standard input.
    fn run_script(&self, script: &str) -> Output {
        let mut path = self.path("tools").into_os_string();
        if self.on_path {
            path.push(":");
            path.push(self.bin_dir());
        }
        if let Some(entry) = &self.path_entry {
            path.push(":");
            path.push(entry);
        }
        let mut cmd = Command::new("/bin/sh");
        cmd.env_clear()
            .env("PATH", path)
            .env("HOME", self.path("home"))
            .env("TMPDIR", self.path("tmp"))
            .env("SHELL", self.shell)
            .current_dir(self.tmp.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = &self.install_dir {
            cmd.env("PARLEY_INSTALL_DIR", dir);
        }
        if let Some(version) = self.version {
            cmd.env("PARLEY_VERSION", version);
        }
        let mut child = cmd.spawn().unwrap();
        // The shell may stop reading early, so a closed pipe is fine.
        let _ = child.stdin.take().unwrap().write_all(script.as_bytes());
        child.wait_with_output().unwrap()
    }

    fn installed(&self) -> Option<String> {
        std::fs::read_to_string(self.bin_dir().join("parley")).ok()
    }

    fn asked_for(&self) -> String {
        std::fs::read_to_string(self.path("urls")).unwrap_or_default()
    }

    /// Neither half-installed programs nor downloads stay behind.
    fn assert_no_leftovers(&self) {
        let names = |dir: PathBuf| -> Vec<String> {
            std::fs::read_dir(dir)
                .map(|entries| {
                    entries
                        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                        .collect()
                })
                .unwrap_or_default()
        };
        let extra: Vec<_> = names(self.bin_dir())
            .into_iter()
            .filter(|name| name != "parley")
            .collect();
        assert!(extra.is_empty(), "left in the install folder: {extra:?}");
        let temp = names(self.path("tmp"));
        assert!(temp.is_empty(), "left in the temp folder: {temp:?}");
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn test_installer_installs_a_download_with_the_right_checksum() {
    for (os, arch, target) in [("Darwin", "arm64", MAC), ("Linux", "x86_64", LINUX)] {
        for tool in ["sha256sum", "shasum"] {
            if find_tool(tool).is_none() {
                continue;
            }
            let download = Download::new(os, arch);
            download.remove_checksum_tools();
            download.add_tool(tool);
            download.put_old_program();
            // A second name for the old program's file shows whether that file was written to.
            // macOS kills a signed program whose file changes in place.
            let old_file = download.path("old-parley");
            std::fs::hard_link(download.bin_dir().join("parley"), &old_file).unwrap();
            let out = download.run();
            assert!(out.status.success(), "{os} {tool}: {}", stderr(&out));
            assert_eq!(download.installed().as_deref(), Some(NEW_PROGRAM));
            assert_eq!(std::fs::read_to_string(&old_file).unwrap(), OLD_PROGRAM);
            assert!(stdout(&out).contains("parley 9.9.9 (new)"));
            assert!(download
                .asked_for()
                .contains(&format!("/v9.9.9/parley-v9.9.9-{target}.tar.gz")));
            download.assert_no_leftovers();
        }
    }
}

#[test]
fn test_installer_stops_when_the_checksum_cannot_be_verified() {
    type Break = fn(&Download);
    let cases: [(&str, Break); 8] = [
        ("wrong checksum", |d| {
            d.write_sums(&format!("{}  parley-v9.9.9-{MAC}.tar.gz\n", "0".repeat(64)))
        }),
        ("no line for this archive", |d| {
            d.write_sums(&format!(
                "{}  parley-v9.9.9-{LINUX}.tar.gz\n",
                "0".repeat(64)
            ))
        }),
        ("empty checksum file", |d| d.write_sums("")),
        ("no checksum file", |d| {
            std::fs::remove_file(d.path("files/SHA256SUMS.txt")).unwrap()
        }),
        ("a line without a checksum", |d| {
            d.write_sums(&format!("  parley-v9.9.9-{MAC}.tar.gz\n"))
        }),
        ("no checksum tool", |d| d.remove_checksum_tools()),
        ("a checksum tool that fails", |d| {
            d.remove_checksum_tools();
            d.stub("sha256sum", "exit 1");
        }),
        ("a checksum tool that says nothing", |d| {
            d.remove_checksum_tools();
            d.stub("sha256sum", "exit 0");
        }),
    ];
    for (name, break_it) in cases {
        let download = Download::mac();
        download.put_old_program();
        break_it(&download);
        let out = download.run();
        assert!(!out.status.success(), "{name}: {}", stdout(&out));
        let err = stderr(&out).to_lowercase();
        assert!(
            err.contains("checksum") && err.contains("nothing was installed"),
            "{name}: {err}"
        );
        assert_eq!(
            download.installed().as_deref(),
            Some(OLD_PROGRAM),
            "{name}: the old program stays"
        );
        assert!(!stdout(&out).contains("(new)"), "{name}: it was started");
        download.assert_no_leftovers();
    }
}

#[test]
fn test_installer_prints_the_path_line_only_when_it_is_needed() {
    for (shell, file) in [
        ("/bin/zsh", "~/.zshrc"),
        ("/bin/bash", "~/.bash_profile"),
        ("/bin/dash", "~/.profile"),
    ] {
        let mut download = Download::mac();
        download.shell = shell;
        let out = download.run();
        let text = stdout(&out);
        assert!(text.contains(file), "{shell}: {text}");
        let line = text
            .lines()
            .map(str::trim)
            .find(|line| line.starts_with("export PATH="))
            .unwrap_or_else(|| panic!("{shell}: no PATH line in {text}"));
        let found = Command::new("/bin/sh")
            .args(["-c", &format!("{line}\nparley")])
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        assert_eq!(stdout(&found), "parley 9.9.9 (new)\n", "{line}");
        let next = format!("{}/parley setup", download.bin_dir().display());
        assert!(text.contains(&next), "{shell}: {text}");
    }

    let mut download = Download::mac();
    download.shell = "/opt/homebrew/bin/fish";
    let text = stdout(&download.run());
    assert!(text.contains("fish_add_path"), "{text}");
    assert!(!text.contains("export PATH="), "{text}");

    let mut download = Download::mac();
    download.on_path = true;
    let text = stdout(&download.run());
    assert!(!text.contains("export PATH="), "{text}");
    assert_eq!(text.lines().last(), Some("  parley setup"), "{text}");

    // The same folder, spelled differently.
    for link in [false, true] {
        let mut download = Download::mac();
        download.path_entry = Some(if link {
            let link = download.path("link");
            std::os::unix::fs::symlink(download.bin_dir(), &link).unwrap();
            link
        } else {
            download.bin_dir().join("")
        });
        let text = stdout(&download.run());
        assert!(!text.contains("not on your PATH"), "{text}");
        assert_eq!(text.lines().last(), Some("  parley setup"), "{text}");
    }
}

#[test]
fn test_installer_connects_agents_to_the_program_in_a_custom_folder() {
    let mut download = Download::mac();
    let dir = download.path("custom");
    download.install_dir = Some(dir.clone());
    let out = download.run();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(dir.join("parley").exists());
    assert!(!download.bin_dir().exists());
    let next = format!("{}/parley setup --no-install-bin", dir.display());
    assert!(stdout(&out).contains(&next), "{}", stdout(&out));
}

#[test]
fn test_installer_says_when_another_parley_comes_first() {
    let mut download = Download::mac();
    download.on_path = true;
    download.stub("parley", "echo other");
    let text = stdout(&download.run());
    let other = download.path("tools/parley");
    assert!(text.contains(&other.display().to_string()), "{text}");
    let next = format!("{}/parley setup", download.bin_dir().display());
    assert!(text.contains(&next), "{text}");
}

#[test]
fn test_installer_explains_how_to_build_from_source() {
    let command = "cargo install --git https://github.com/Radek44/parley --locked";
    for (os, arch) in [("Darwin", "x86_64"), ("Linux", "aarch64")] {
        let download = Download::new(os, arch);
        let out = download.run();
        assert_eq!(out.status.code(), Some(1));
        let err = stderr(&out);
        assert!(err.contains(&format!("{os}/{arch}")), "{err}");
        assert!(err.contains(command), "{err}");
        assert_eq!(download.asked_for(), "", "nothing to download");
    }

    let windows = Download::new("MINGW64_NT-10.0", "x86_64").run();
    assert_eq!(windows.status.code(), Some(1));
    assert!(stderr(&windows).contains("WSL"), "{}", stderr(&windows));

    let download = Download::mac();
    std::fs::remove_file(download.path("files/latest")).unwrap();
    let out = download.run();
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains(command), "{}", stderr(&out));
    assert_eq!(download.installed(), None);
}

#[test]
fn test_installer_keeps_the_old_program_when_the_new_one_does_not_start() {
    let download = Download::new("Linux", "x86_64");
    download.put_old_program();
    download.pack("#!/bin/sh\necho 'libc.so.6: version not found' >&2\nexit 1\n");
    let out = download.run();
    assert!(!out.status.success(), "{}", stdout(&out));
    assert!(
        stderr(&out).contains("version not found"),
        "{}",
        stderr(&out)
    );
    assert_eq!(download.installed().as_deref(), Some(OLD_PROGRAM));
    download.assert_no_leftovers();
}

#[test]
fn test_installer_refuses_a_folder_in_the_place_of_the_program() {
    let download = Download::mac();
    let place = download.bin_dir().join("parley");
    std::fs::create_dir_all(&place).unwrap();
    let out = download.run();
    assert!(!out.status.success(), "{}", stdout(&out));
    assert!(stderr(&out).contains("is a folder"), "{}", stderr(&out));
    assert_eq!(std::fs::read_dir(&place).unwrap().count(), 0);
    download.assert_no_leftovers();
}

#[test]
fn test_installer_cut_off_halfway_does_nothing() {
    let script = std::fs::read_to_string(repo_file("scripts/install.sh")).unwrap();
    let last_line = script.trim_end().rfind('\n').unwrap();
    let download = Download::mac();
    for cut in (0..last_line).step_by(97).chain([last_line]) {
        let end = (0..=cut).rev().find(|i| script.is_char_boundary(*i));
        download.run_script(&script[..end.unwrap()]);
        assert_eq!(download.asked_for(), "", "cut after {cut} bytes");
        assert!(!download.bin_dir().exists(), "cut after {cut} bytes");
    }
}

#[test]
fn test_installer_accepts_a_version_with_or_without_the_v() {
    for version in ["9.9.9", "v9.9.9"] {
        let mut download = Download::mac();
        download.version = Some(version);
        let out = download.run();
        assert!(out.status.success(), "{version}: {}", stderr(&out));
        assert_eq!(download.installed().as_deref(), Some(NEW_PROGRAM));
    }
}

#[test]
fn test_release_tag_has_to_match_the_version() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("scripts")).unwrap();
    let script = tmp.path().join("scripts/release-tag.sh");
    std::fs::copy(repo_file("scripts/release-tag.sh"), &script).unwrap();
    let manifest = tmp.path().join("Cargo.toml");
    std::fs::write(
        &manifest,
        "[package]\nname = \"parley\"\nversion = \"1.2.3\"\n\n[dependencies.x]\nversion = \"4\"\n",
    )
    .unwrap();
    let run = |args: &[&str]| {
        Command::new("sh")
            .arg(&script)
            .args(args)
            .current_dir("/")
            .output()
            .unwrap()
    };
    assert_eq!(stdout(&run(&[])), "v1.2.3\n");
    assert_eq!(stdout(&run(&["v1.2.3"])), "v1.2.3\n");
    for tag in ["v1.2.4", "1.2.3", "v1.2", "v1.2.3-rc1", "v4", ""] {
        let out = run(&[tag]);
        assert!(!out.status.success(), "{tag:?} was accepted");
        assert_eq!(stdout(&out), "", "{tag:?}");
        assert!(stderr(&out).contains("v1.2.3"), "{}", stderr(&out));
    }
    std::fs::write(&manifest, "[package]\nname = \"parley\"\n").unwrap();
    assert!(!run(&[]).status.success(), "no version to compare with");
}

fn workflow(name: &str) -> serde_yaml::Value {
    let text = std::fs::read_to_string(repo_file(".github/workflows").join(name)).unwrap();
    serde_yaml::from_str(&text).unwrap()
}

#[test]
fn test_workflows_pin_actions_and_only_read() {
    let mut seen = 0;
    for entry in std::fs::read_dir(repo_file(".github/workflows")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_string();
        for line in std::fs::read_to_string(&path).unwrap().lines() {
            let Some((_, action)) = line.split_once("uses:") else {
                continue;
            };
            let commit = action.split_once('@').unwrap().1.split(' ').next().unwrap();
            assert!(
                commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()),
                "{name}: {action} is not pinned to a commit"
            );
            seen += 1;
        }
        let flow = workflow(&name);
        assert_eq!(
            serde_json::to_value(&flow["permissions"]).unwrap(),
            json!({"contents": "read"}),
            "{name}"
        );
        for (job, spec) in flow["jobs"].as_mapping().unwrap() {
            let job = job.as_str().unwrap();
            let expected = match (name.as_str(), job) {
                ("release.yml", "publish") => json!({"contents": "write"}),
                ("pages.yml", "check") => json!({"pages": "read"}),
                ("pages.yml", "deploy") => {
                    json!({"contents": "read", "pages": "write", "id-token": "write"})
                }
                _ => Value::Null,
            };
            assert_eq!(
                serde_json::to_value(&spec["permissions"]).unwrap(),
                expected,
                "{name}: {job}"
            );
        }
    }
    assert!(seen > 0);
}

/// The first step of `job` that runs `command`.
fn step<'a>(flow: &'a serde_yaml::Value, job: &str, command: &str) -> &'a serde_yaml::Value {
    flow["jobs"][job]["steps"]
        .as_sequence()
        .unwrap()
        .iter()
        .find(|step| {
            step["run"]
                .as_str()
                .is_some_and(|run| run.contains(command))
        })
        .unwrap_or_else(|| panic!("{job}: no step runs {command}"))
}

#[test]
fn test_a_version_with_a_suffix_becomes_a_pre_release() {
    let flow = workflow("release.yml");
    let script = step(&flow, "publish", "gh release create")["run"]
        .as_str()
        .unwrap();
    let tmp = tempfile::tempdir().unwrap();
    write_program(&tmp.path().join("gh"), "#!/bin/sh\necho \"$*\"\n");
    for (tag, pre_release) in [("v1.2.3", false), ("v1.2.3-rc.1", true)] {
        let out = Command::new("bash")
            .args(["-e", "-c", script])
            .env("PATH", format!("{}:/usr/bin:/bin", tmp.path().display()))
            .env("TAG", tag)
            .env("GITHUB_REPOSITORY", "owner/name")
            .current_dir(tmp.path())
            .output()
            .unwrap();
        let text = stdout(&out);
        assert!(text.contains(&format!("release create {tag} ")), "{text}");
        assert_eq!(text.contains("--prerelease"), pre_release, "{text}");
    }
}

#[test]
fn test_only_a_pushed_tag_publishes_a_release() {
    let flow = workflow("release.yml");
    assert_eq!(
        serde_json::to_value(&flow["on"]).unwrap(),
        json!({"push": {"tags": ["v*"]}, "workflow_dispatch": null})
    );
    let jobs = flow["jobs"].as_mapping().unwrap();
    for (job, spec) in jobs {
        let job = job.as_str().unwrap();
        let text = serde_yaml::to_string(spec).unwrap();
        assert_eq!(text.contains("gh release"), job == "publish", "{job}");
        if job == "publish" {
            assert_eq!(spec["if"].as_str(), Some("github.event_name == 'push'"));
        }
    }

    // Nothing is published before the tag was compared, the tests passed and the files were tried.
    let needs = |job: &str| serde_json::to_value(&flow["jobs"][job]["needs"]).unwrap();
    assert_eq!(needs("build"), json!("tag"));
    assert_eq!(needs("check"), json!("build"));
    assert_eq!(needs("publish"), json!(["tag", "check"]));
    for (job, commands) in [
        ("tag", vec!["scripts/release-tag.sh \"$GITHUB_REF_NAME\""]),
        (
            "build",
            vec!["cargo test --locked", "scripts/try-release.sh"],
        ),
        ("check", vec!["scripts/try-release.sh /parley/dist"]),
    ] {
        assert!(flow["jobs"][job]["if"].is_null(), "{job}");
        for command in commands {
            let step = step(&flow, job, command);
            assert!(step["if"].is_null(), "{job}: {command}");
            assert!(step["continue-on-error"].is_null(), "{job}: {command}");
        }
    }

    // Whatever the installer asks for is what the workflow builds.
    let installer = std::fs::read_to_string(repo_file("scripts/install.sh")).unwrap();
    let mut built: Vec<_> = flow["jobs"]["build"]["strategy"]["matrix"]["include"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|entry| entry["target"].as_str().unwrap().to_string())
        .collect();
    let mut wanted: Vec<_> = installer
        .lines()
        .filter_map(|line| line.trim().strip_prefix("TARGET=\""))
        .map(|rest| rest.trim_end_matches('"').to_string())
        .collect();
    built.sort();
    wanted.sort();
    assert_eq!(built, wanted);
}
