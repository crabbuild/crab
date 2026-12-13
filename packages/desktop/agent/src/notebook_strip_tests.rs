use super::*;
use std::process::Command;
use tempfile::TempDir;

fn sh(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git command failed")
}

fn git_init_repo() -> (TempDir, std::path::PathBuf) {
    let td = tempfile::tempdir().expect("tempdir");
    let root = td.path().to_path_buf();
    sh(&root, &["init", "--initial-branch=main"]);
    sh(&root, &["config", "user.email", "test@test.com"]);
    sh(&root, &["config", "user.name", "Test"]);
    // Initial commit so the index exists.
    std::fs::write(root.join("README.md"), "# test\n").expect("write");
    sh(&root, &["add", "."]);
    sh(&root, &["commit", "-m", "init"]);
    (td, root)
}

/// Sample notebook with outputs and execution counts.
fn sample_notebook() -> &'static str {
    r##"{
 "cells": [
  {
   "cell_type": "code",
   "execution_count": 1,
   "metadata": {},
   "outputs": [
    {
     "output_type": "stream",
     "name": "stdout",
     "text": ["hello\n"]
    }
   ],
   "source": ["print('hello')"]
  },
  {
   "cell_type": "markdown",
   "metadata": {},
   "source": ["# Title"]
  },
  {
   "cell_type": "code",
   "execution_count": null,
   "metadata": {},
   "outputs": [],
   "source": ["x = 1"]
  },
  {
   "cell_type": "code",
   "execution_count": 3,
   "metadata": {},
   "outputs": [
    {
     "output_type": "execute_result",
     "data": {"text/plain": ["42"]},
     "metadata": {},
     "execution_count": 3
    }
   ],
   "source": ["40 + 2"]
  }
 ],
 "metadata": {
  "kernelspec": {
   "display_name": "Python 3",
   "language": "python",
   "name": "python3"
  }
 },
 "nbformat": 4,
 "nbformat_minor": 5
}"##
}

#[test]
fn strip_code_cell_outputs_counts_correctly() {
    let mut nb: Value = serde_json::from_str(sample_notebook()).unwrap();
    let count = strip_code_cell_outputs(&mut nb).unwrap();
    // Two code cells had non-empty outputs (cell 0 and cell 3).
    assert_eq!(count, 2);
}

#[test]
fn strip_code_cell_outputs_clears_outputs_and_execution_count() {
    let mut nb: Value = serde_json::from_str(sample_notebook()).unwrap();
    strip_code_cell_outputs(&mut nb).unwrap();

    let cells = nb["cells"].as_array().unwrap();
    for cell in cells {
        let cell_type = cell["cell_type"].as_str().unwrap();
        if cell_type == "code" {
            assert_eq!(cell["outputs"], json!([]));
            assert_eq!(cell["execution_count"], Value::Null);
        }
    }
}

#[test]
fn strip_preserves_markdown_cells() {
    let mut nb: Value = serde_json::from_str(sample_notebook()).unwrap();
    strip_code_cell_outputs(&mut nb).unwrap();

    let cells = nb["cells"].as_array().unwrap();
    let md_cell = &cells[1];
    assert_eq!(md_cell["cell_type"], "markdown");
    assert_eq!(md_cell["source"], json!(["# Title"]));
}

#[tokio::test]
async fn notebook_strip_outputs_stages_stripped_version() {
    let (_td, root) = git_init_repo();

    // Write a notebook with outputs.
    let nb_path = root.join("analysis.ipynb");
    std::fs::write(&nb_path, sample_notebook()).expect("write notebook");

    // Stage the original first.
    sh(&root, &["add", "analysis.ipynb"]);

    // Now strip and re-stage.
    let params = NotebookStripParams {
        repo_id: "test".to_owned(),
        path: "analysis.ipynb".to_owned(),
    };
    let result = notebook_strip_outputs(&root, &params).await.unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["stripped_cells"], 2);

    // Verify the staged content has no outputs by reading from the index.
    let show_output = Command::new("git")
        .args(["show", ":analysis.ipynb"])
        .current_dir(&root)
        .output()
        .expect("git show");
    let staged_content = String::from_utf8_lossy(&show_output.stdout);
    let staged_nb: Value = serde_json::from_str(&staged_content).unwrap();

    let cells = staged_nb["cells"].as_array().unwrap();
    for cell in cells {
        if cell["cell_type"].as_str() == Some("code") {
            assert_eq!(
                cell["outputs"],
                json!([]),
                "staged code cell should have empty outputs"
            );
            assert_eq!(cell["execution_count"], Value::Null);
        }
    }

    // Verify the working tree file is untouched.
    let disk_content = std::fs::read_to_string(&nb_path).expect("read disk");
    let disk_nb: Value = serde_json::from_str(&disk_content).unwrap();
    let first_cell = &disk_nb["cells"][0];
    assert!(
        !first_cell["outputs"].as_array().unwrap().is_empty(),
        "working tree file should still have outputs"
    );
}
