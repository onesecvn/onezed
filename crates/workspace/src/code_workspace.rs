use anyhow::{Context as _, Result};
use fs::Fs;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use url::Url;
use util::{ResultExt as _, paths::PathWithPosition};

const CODE_WORKSPACE_EXTENSION: &str = "code-workspace";

#[derive(Deserialize)]
struct CodeWorkspaceFile {
    #[serde(default)]
    folders: Vec<CodeWorkspaceFolder>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CodeWorkspaceFolder {
    Path { path: PathBuf },
    Uri { uri: String },
}

impl CodeWorkspaceFolder {
    fn resolve(self, workspace_file_directory: &Path) -> Result<PathBuf> {
        match self {
            Self::Path { path } => Ok(workspace_file_directory.join(path)),
            Self::Uri { uri } => {
                let url =
                    Url::parse(&uri).with_context(|| format!("invalid folder uri {uri:?}"))?;
                anyhow::ensure!(
                    url.scheme() == "file",
                    "folder uri {uri:?} is not a local folder"
                );
                url.to_file_path()
                    .ok()
                    .with_context(|| format!("folder uri {uri:?} is not a valid file path"))
            }
        }
    }
}

pub fn is_code_workspace_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == CODE_WORKSPACE_EXTENSION)
}

/// Returns the folders listed in a VS Code `.code-workspace` file.
///
/// Returns `None` when `path` is not an existing `.code-workspace` file, or when none of its
/// folders can be opened, so that callers open the file itself in an editor instead.
pub async fn workspace_file_folders(fs: &dyn Fs, path: &Path) -> Option<Vec<PathBuf>> {
    if !is_code_workspace_file(path) || !fs.is_file(path).await {
        return None;
    }
    let folders = read_workspace_file_folders(fs, path)
        .await
        .with_context(|| format!("reading workspace file {path:?}"))
        .log_err()?;
    if folders.is_empty() {
        log::error!("workspace file {path:?} lists no folder that exists");
        return None;
    }
    Some(folders)
}

async fn read_workspace_file_folders(fs: &dyn Fs, path: &Path) -> Result<Vec<PathBuf>> {
    let content = fs.load(path).await?;
    let workspace_file: CodeWorkspaceFile = settings::parse_json_with_comments(&content)?;
    let workspace_file_directory = path
        .parent()
        .context("workspace file has no parent directory")?;

    let mut folders = Vec::with_capacity(workspace_file.folders.len());
    for folder in workspace_file.folders {
        let Some(folder) = folder.resolve(workspace_file_directory).log_err() else {
            continue;
        };
        match fs.canonicalize(&folder).await {
            Ok(folder) if fs.is_dir(&folder).await => folders.push(folder),
            _ => {
                log::warn!("skipping folder {folder:?} of workspace file {path:?}: not a directory")
            }
        }
    }
    Ok(folders)
}

/// Replaces each `.code-workspace` file in `paths` with the folders it lists.
pub async fn expand_workspace_files(fs: &dyn Fs, paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut expanded = Vec::with_capacity(paths.len());
    for path in paths {
        match workspace_file_folders(fs, &path).await {
            Some(folders) => expanded.extend(folders),
            None => expanded.push(path),
        }
    }
    expanded
}

/// Replaces each `.code-workspace` file in `paths` with the folders it lists.
pub async fn expand_workspace_files_with_position(
    fs: &dyn Fs,
    paths: Vec<PathWithPosition>,
) -> Vec<PathWithPosition> {
    let mut expanded = Vec::with_capacity(paths.len());
    for path in paths {
        // A position such as `project.code-workspace:3` asks to edit the file itself.
        let folders = if path.row.is_none() {
            workspace_file_folders(fs, &path.path).await
        } else {
            None
        };
        match folders {
            Some(folders) => expanded.extend(folders.into_iter().map(PathWithPosition::from_path)),
            None => expanded.push(path),
        }
    }
    expanded
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use serde_json::json;
    use util::path;

    async fn fake_fs(cx: &mut TestAppContext, workspace_file: &str) -> std::sync::Arc<FakeFs> {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/projects"),
            json!({
                "app": {
                    "project.code-workspace": workspace_file,
                    "frontend": { "src": {} },
                    "backend": { "src": {} },
                    "notes.txt": "",
                },
                "shared": { "lib": {} },
            }),
        )
        .await;
        fs
    }

    #[gpui::test]
    async fn test_expands_relative_and_absolute_folders(cx: &mut TestAppContext) {
        let workspace_file = json!({
            "folders": [
                { "path": "frontend" },
                { "name": "Backend", "path": "./backend" },
                { "path": "../shared" },
                { "path": path!("/projects/app") },
            ],
            "settings": { "editor.tabSize": 2 },
        })
        .to_string();
        let fs = fake_fs(cx, &workspace_file).await;

        let expanded = expand_workspace_files(
            fs.as_ref(),
            vec![PathBuf::from(path!("/projects/app/project.code-workspace"))],
        )
        .await;

        assert_eq!(
            expanded,
            vec![
                PathBuf::from(path!("/projects/app/frontend")),
                PathBuf::from(path!("/projects/app/backend")),
                PathBuf::from(path!("/projects/shared")),
                PathBuf::from(path!("/projects/app")),
            ]
        );
    }

    #[gpui::test]
    async fn test_accepts_comments_and_trailing_commas(cx: &mut TestAppContext) {
        let workspace_file = r#"{
            // Folders shown in the explorer
            "folders": [
                { "path": "frontend" },
                { "path": "backend" },
            ],
        }"#;
        let fs = fake_fs(cx, workspace_file).await;

        let folders = workspace_file_folders(
            fs.as_ref(),
            Path::new(path!("/projects/app/project.code-workspace")),
        )
        .await;

        assert_eq!(
            folders,
            Some(vec![
                PathBuf::from(path!("/projects/app/frontend")),
                PathBuf::from(path!("/projects/app/backend")),
            ])
        );
    }

    #[gpui::test]
    async fn test_resolves_file_uris_and_skips_unusable_folders(cx: &mut TestAppContext) {
        let shared_uri = Url::from_file_path(path!("/projects/shared"))
            .expect("absolute path converts to a file uri")
            .to_string();
        let workspace_file = json!({
            "folders": [
                { "uri": shared_uri },
                { "uri": "vscode-remote://ssh-remote+host/home/project" },
                { "path": "missing" },
                { "path": "notes.txt" },
                { "path": "frontend" },
            ],
        })
        .to_string();
        let fs = fake_fs(cx, &workspace_file).await;

        let folders = workspace_file_folders(
            fs.as_ref(),
            Path::new(path!("/projects/app/project.code-workspace")),
        )
        .await;

        assert_eq!(
            folders,
            Some(vec![
                PathBuf::from(path!("/projects/shared")),
                PathBuf::from(path!("/projects/app/frontend")),
            ])
        );
    }

    #[gpui::test]
    async fn test_keeps_paths_that_cannot_be_expanded(cx: &mut TestAppContext) {
        for workspace_file in [
            "not json",
            r#"{ "folders": [] }"#,
            r#"{ "folders": [{ "path": "missing" }] }"#,
        ] {
            let fs = fake_fs(cx, workspace_file).await;
            let paths = vec![PathBuf::from(path!("/projects/app/project.code-workspace"))];
            assert_eq!(
                expand_workspace_files(fs.as_ref(), paths.clone()).await,
                paths,
                "workspace file contents: {workspace_file}"
            );
        }

        let fs = fake_fs(cx, r#"{ "folders": [{ "path": "frontend" }] }"#).await;
        let paths = vec![
            PathBuf::from(path!("/projects/app/new.code-workspace")),
            PathBuf::from(path!("/projects/app/notes.txt")),
            PathBuf::from(path!("/projects/app/frontend")),
        ];
        assert_eq!(
            expand_workspace_files(fs.as_ref(), paths.clone()).await,
            paths
        );
    }

    #[gpui::test]
    async fn test_expands_only_paths_without_position(cx: &mut TestAppContext) {
        let fs = fake_fs(cx, r#"{ "folders": [{ "path": "frontend" }] }"#).await;
        let workspace_file = path!("/projects/app/project.code-workspace");

        let expanded = expand_workspace_files_with_position(
            fs.as_ref(),
            vec![
                PathWithPosition::from_path(PathBuf::from(workspace_file)),
                PathWithPosition::parse_str(&format!("{workspace_file}:3")),
                PathWithPosition::parse_str(path!("/projects/app/notes.txt:1")),
            ],
        )
        .await;

        assert_eq!(
            expanded,
            vec![
                PathWithPosition::from_path(PathBuf::from(path!("/projects/app/frontend"))),
                PathWithPosition::parse_str(&format!("{workspace_file}:3")),
                PathWithPosition::parse_str(path!("/projects/app/notes.txt:1")),
            ]
        );
    }
}
