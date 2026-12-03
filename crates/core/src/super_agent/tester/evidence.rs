use super::{
    formats::{self, CheckProtocol, Counts, Parser},
    *,
};
use crate::tools::bash_process::ShellObserver;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, io::Read, sync::Mutex};
use tokio::sync::oneshot;

// Bounded independently of suite duration. The raw stream digest and counts
// cover the entire stream. A malformed oversized line cannot attest a pass.
const LINE_LIMIT: usize = 1024 * 1024;
struct Pipe {
    pending: Vec<u8>,
    first: Vec<u8>,
    hash: Sha256,
    parser: Parser,
    error: Option<String>,
}
impl Pipe {
    fn new(format: &CheckProtocol) -> Result<Self> {
        Ok(Self {
            pending: Vec::new(),
            first: Vec::new(),
            hash: Sha256::new(),
            parser: Parser::new(format)?,
            error: None,
        })
    }
    fn feed(&mut self, bytes: &[u8], stderr: bool) {
        self.hash.update(bytes);
        let keep = bytes.len().min(8192usize.saturating_sub(self.first.len()));
        self.first.extend_from_slice(&bytes[..keep]);
        if self.error.is_some() {
            return;
        }
        for span in bytes.split_inclusive(|b| matches!(b, b'\n' | b'\r')) {
            if self.pending.len() + span.len() > LINE_LIMIT {
                self.error = Some("Test output line exceeds capture limit".into());
                return;
            }
            self.pending.extend_from_slice(span);
            if matches!(span.last(), Some(b'\n' | b'\r')) {
                self.line(stderr);
            }
        }
    }
    fn line(&mut self, stderr: bool) {
        let text = formats::normalize(&String::from_utf8_lossy(&self.pending));
        if let Err(e) = self.parser.line(text.trim_end_matches('\n'), stderr) {
            self.error.get_or_insert_with(|| e.to_string());
        }
        self.pending.clear();
    }
}

pub(super) struct Observer {
    auto: bool,
    output_dir: PathBuf,
    pipes: Mutex<[Pipe; 2]>,
    done: Mutex<Option<oneshot::Sender<Value>>>,
}
impl Observer {
    pub fn new(dir: PathBuf, format: &CheckProtocol) -> Result<(Self, oneshot::Receiver<Value>)> {
        fs::create_dir(&dir)?;
        let (tx, rx) = oneshot::channel();
        Ok((
            Self {
                auto: matches!(format, CheckProtocol::Auto { .. }),
                output_dir: dir,
                pipes: Mutex::new([Pipe::new(format)?, Pipe::new(format)?]),
                done: Mutex::new(Some(tx)),
            },
            rx,
        ))
    }
    pub fn evidence(&self) -> (Value, bool, Result<Counts>) {
        let mut pipes = self.pipes.lock().unwrap();
        let mut evidence = Vec::new();
        for (i, p) in pipes.iter_mut().enumerate() {
            if !p.pending.is_empty() {
                p.line(i == 1);
            }
            evidence.push(json!({"sha256":format!("{:x}",p.hash.clone().finalize()),"first_output":String::from_utf8_lossy(&p.first),"matched_line":p.parser.witness}));
        }
        let known = pipes
            .iter()
            .filter_map(|p| p.parser.known_suite)
            .collect::<Vec<_>>();
        let totals = pipes.iter().try_fold(Counts::default(), |mut sum, p| {
            if let Some(error) = &p.error {
                anyhow::bail!("{error}");
            }
            sum.combine(p.parser.finish()?)?;
            Ok(sum)
        });
        let recognized = !known.is_empty();
        let totals = totals.and_then(|sum| {
            if recognized && !self.auto {
                let mut counts = Counts::default();
                for c in known {
                    counts.combine(c)?;
                }
                ensure!(
                    counts.executed() > 0 && counts.failed == 0,
                    "Named check contradicts suite results"
                );
            }
            Ok(sum)
        });
        (json!(evidence), recognized, totals)
    }
}
impl ShellObserver for Observer {
    fn output_dir(&self) -> &Path {
        &self.output_dir
    }
    fn bytes(&self, stderr: bool, bytes: &[u8]) {
        self.pipes.lock().unwrap()[usize::from(stderr)].feed(bytes, stderr);
    }
    fn finished(&self, result: &Value) {
        if let Some(done) = self.done.lock().unwrap().take() {
            let _ = done.send(result.clone());
        }
    }
}

/// Hash the working bytes for the host-enumerated pinned paths. Ignore new
/// build products, but never trust a post-command Git index or a rewritten manifest.
#[derive(PartialEq, Eq)]
pub(super) struct InputFiles {
    root: PathBuf,
    entries: BTreeMap<PathBuf, (u32, Vec<u8>)>,
}
impl InputFiles {
    pub fn capture(root: &Path, paths: impl IntoIterator<Item = PathBuf>) -> Result<Self> {
        let root = root.canonicalize()?;
        let entries = paths
            .into_iter()
            .map(|path| Ok((path.clone(), file_identity(&root, &path)?)))
            .collect::<Result<_>>()?;
        Ok(Self { root, entries })
    }
    pub fn verify(&self) -> Result<()> {
        ensure!(
            self.root.canonicalize()? == self.root,
            "Pinned checkout moved"
        );
        for (rel, expected) in &self.entries {
            ensure!(
                &file_identity(&self.root, rel)? == expected,
                "Pinned input changed: {}",
                rel.display()
            );
        }
        Ok(())
    }
}

fn file_identity(root: &Path, rel: &Path) -> Result<(u32, Vec<u8>)> {
    ensure!(
        rel.components()
            .all(|p| matches!(p, std::path::Component::Normal(_))),
        "Unsafe input path"
    );
    let file = root.join(rel);
    ensure!(
        file.parent().context("Missing parent")?.canonicalize()? == file.parent().unwrap(),
        "Pinned input parent redirected"
    );
    let metadata = file.symlink_metadata()?;
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::MetadataExt;
        metadata.mode()
    };
    #[cfg(not(unix))]
    let mode = u32::from(metadata.permissions().readonly());
    let mut hash = Sha256::new();
    if metadata.is_file() {
        hash.update(b"file");
        std::io::copy(&mut fs::File::open(file)?, &mut hash)?;
    } else if metadata.is_symlink() {
        ensure!(
            file.canonicalize()?.starts_with(root),
            "Pinned symlink escapes checkout"
        );
        hash.update(b"link");
        hash.update(fs::read_link(file)?.as_os_str().as_encoded_bytes());
    } else {
        ensure!(metadata.is_dir(), "Unsupported pinned input");
        hash.update(b"directory");
    }
    Ok((mode, hash.finalize().to_vec()))
}

pub(super) struct JunitFiles {
    pattern: globset::GlobSet,
    checkout: PathBuf,
    scratch: PathBuf,
    before: BTreeMap<PathBuf, String>,
}
impl JunitFiles {
    pub fn prepare(root: &Path, scratch: &Path, patterns: &[String]) -> Result<Self> {
        let mut builder = globset::GlobSetBuilder::new();
        ensure!(!patterns.is_empty(), "Missing JUnit report pattern");
        for p in patterns {
            ensure!(
                super::super::discovery::is_plain_relative_path(p) && p.ends_with(".xml"),
                "Expected relative JUnit XML pattern"
            );
            builder.add(
                globset::GlobBuilder::new(p)
                    .literal_separator(true)
                    .build()?,
            );
        }
        let mut files = Self {
            pattern: builder.build()?,
            checkout: root.canonicalize()?,
            scratch: scratch.canonicalize()?,
            before: BTreeMap::new(),
        };
        files
            .visit(&files.checkout, |path, bytes| {
                Ok((path.to_owned(), digest(bytes)))
            })?
            .into_iter()
            .for_each(|(p, h)| {
                files.before.insert(p, h);
            });
        Ok(files)
    }
    fn visit<T>(
        &self,
        root: &Path,
        mut f: impl FnMut(&Path, &[u8]) -> Result<T>,
    ) -> Result<Vec<T>> {
        let mut result = Vec::new();
        ensure!(
            root.canonicalize()? == root,
            "JUnit output directory redirected"
        );
        for entry in walkdir::WalkDir::new(root)
            .follow_root_links(false)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| e.file_name() != ".git")
        {
            let entry = entry?;
            let rel = entry.path().strip_prefix(root)?;
            if !entry.file_type().is_file() || !self.pattern.is_match(rel) {
                continue;
            }
            let mut bytes = Vec::new();
            fs::File::open(entry.path())?
                .take(64 * 1024 * 1024 + 1)
                .read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() <= 64 * 1024 * 1024,
                "JUnit report exceeds artifact limit"
            );
            result.push(f(rel, &bytes)?);
        }
        Ok(result)
    }
    pub fn read(&self, counts: &mut Counts, auto: bool) -> Result<Value> {
        let mut reports = Vec::new();
        // Scratch was created empty by the host. Checked-in report fixtures
        // are excluded using the pre-command digest from the selected input.
        for (directory, root) in [("checkout", &self.checkout), ("scratch", &self.scratch)] {
            self.visit(root, |path, bytes| {
                let hash = digest(bytes);
                if directory == "scratch" || self.before.get(path) != Some(&hash) {
                    if auto && !is_junit(bytes)? {
                        return Ok(());
                    }
                    formats::junit(bytes, counts)?;
                    reports.push(json!({"directory":directory,"path":path,"sha256":hash}));
                }
                Ok(())
            })?;
        }
        ensure!(auto || !reports.is_empty(), "No new JUnit output");
        Ok(json!(reports))
    }
}

fn is_junit(bytes: &[u8]) -> Result<bool> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(bytes);
    loop {
        match reader.read_event() {
            Ok(Event::Start(tag) | Event::Empty(tag)) => {
                return Ok(matches!(
                    tag.local_name().as_ref(),
                    b"testsuite" | b"testsuites"
                ))
            }
            Ok(Event::Eof) | Err(_) => return Ok(false),
            _ => {}
        }
    }
}
