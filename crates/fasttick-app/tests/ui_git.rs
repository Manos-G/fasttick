//! Headless UI tests for the VS Code–style Git Source Control panel,
//! Git Graph commit DAG + inspector, and live Visual Tree Diff integration.

use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Duration;

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use fasttick_app::app::{FastTickApp, Mode, StartOptions};
use fasttick_app::canvas::NodeSource;
use fasttick_app::dock;
use fasttick_app::git::GitSubTab;
use fasttick_app::theme::ThemeChoice;
use fasttick_core::diff::NodeDiffKind;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("git must be installed");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn wait_until_idle(harness: &mut Harness<'static, FastTickApp>) {
    for _ in 0..200 {
        harness.step();
        if !harness.state().git().busy && harness.state().git().repo.is_some() {
            harness.step();
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("Timed out waiting for Git background job to finish");
}

fn wait_for<F: Fn(&FastTickApp) -> bool>(harness: &mut Harness<'static, FastTickApp>, pred: F) {
    for _ in 0..200 {
        harness.step();
        if pred(harness.state()) {
            harness.step();
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("Timed out waiting for Git condition");
}

fn create_branching_bt_repo(dir: &Path) -> (std::path::PathBuf, String) {
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.name", "Robot Dev"]);
    git(dir, &["config", "user.email", "dev@robot.local"]);

    let path = dir.join("pick_place.xml");
    let v1 = r#"<root BTCPP_format="4" main_tree_to_execute="PickPlace">
  <BehaviorTree ID="PickPlace">
    <Sequence name="root_seq">
      <Action ID="MoveTo" name="move_to_bin" speed="0.5"/>
      <Action ID="OldCalibrate" name="old_calibrate"/>
    </Sequence>
  </BehaviorTree>
</root>
"#;
    std::fs::write(&path, v1).unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "Initial pick and place tree"]);
    git(dir, &["tag", "v0.1.0"]);
    let base_hash = git(dir, &["rev-parse", "HEAD"]);

    // Create a feature branch adding a grasp step.
    git(dir, &["checkout", "-b", "feat/grasp-retry"]);
    let v_feat = r#"<root BTCPP_format="4" main_tree_to_execute="PickPlace">
  <BehaviorTree ID="PickPlace">
    <Sequence name="root_seq">
      <Action ID="MoveTo" name="move_to_bin" speed="0.5"/>
      <Action ID="OldCalibrate" name="old_calibrate"/>
      <Action ID="GraspPart" name="grasp_part"/>
    </Sequence>
  </BehaviorTree>
</root>
"#;
    std::fs::write(&path, v_feat).unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "Add GraspPart action"]);

    // Make a parallel commit on main so the merge creates a 2-lane Git Graph!
    git(dir, &["checkout", "main"]);
    std::fs::write(dir.join("README.md"), "# Robot Pick & Place Trees\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "Add repository README"]);

    // Merge feature branch into main (2 parents -> 2 lanes in Git Graph).
    git(
        dir,
        &[
            "merge",
            "--no-ff",
            "feat/grasp-retry",
            "-m",
            "Merge branch 'feat/grasp-retry'",
        ],
    );

    (path, base_hash)
}

#[test]
fn git_panel_source_control_visual_diff_stage_and_commit() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _base_hash) = create_branching_bt_repo(dir.path());

    // Introduce uncommitted working-tree edits: modify speed, remove old_calibrate, add verify_grip.
    let modified = r#"<root BTCPP_format="4" main_tree_to_execute="PickPlace">
  <BehaviorTree ID="PickPlace">
    <Sequence name="root_seq">
      <Action ID="MoveTo" name="move_to_bin" speed="0.25"/>
      <Action ID="GraspPart" name="grasp_part"/>
      <Action ID="VerifyGrip" name="verify_grip"/>
    </Sequence>
  </BehaviorTree>
</root>
"#;
    std::fs::write(&path, modified).unwrap();

    let options = StartOptions {
        open: vec![path.clone()],
        theme: Some(ThemeChoice::Light),
        mode: Some(Mode::Edit),
        connect: None,
    };
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .with_theme(egui::Theme::Light)
        .with_max_steps(64)
        .with_step_dt(1.0 / 30.0)
        .build_eframe(move |cc| FastTickApp::new(cc, options));
    harness.run();

    // Git panel is closed by default.
    assert!(!dock::contains(
        harness.state().dock(Mode::Edit),
        dock::Tab::Git
    ));

    // Open Git panel from top bar.
    harness.get_by_label("Git").click();
    wait_until_idle(&mut harness);
    assert!(dock::contains(
        harness.state().dock(Mode::Edit),
        dock::Tab::Git
    ));

    // Snapshot has branch, 2-lane commit graph, and 1 unstaged modified file.
    {
        let g = harness.state().git();
        let repo = g.repo.as_ref().unwrap();
        assert_eq!(repo.branch, "main");
        assert_eq!(repo.commits.len(), 4);
        assert!(
            g.graph_lanes >= 2,
            "expected >= 2 graph lanes, got {}",
            g.graph_lanes
        );
        assert_eq!(repo.unstaged.len(), 1);
        assert_eq!(repo.unstaged[0].repo_path, "pick_place.xml");
        assert_eq!(repo.unstaged[0].status, 'M');
        assert_eq!(g.diff.counts(), (1, 1, 0, 1));
    }

    // Visual diff overlay is live on the canvas: Added, Modified, and Removed ghost card!
    {
        let view = harness.state().workspace().active().unwrap();
        let ctree = view.canvas.tree();
        assert!(
            ctree
                .nodes()
                .iter()
                .any(|n| { n.label == "verify_grip" && n.deco.diff == Some(NodeDiffKind::Added) })
        );
        assert!(
            ctree.nodes().iter().any(|n| {
                n.label == "move_to_bin" && n.deco.diff == Some(NodeDiffKind::Modified)
            })
        );
        assert!(ctree.nodes().iter().any(|n| {
            matches!(n.source, NodeSource::DiffGhost(_))
                && n.label == "old_calibrate"
                && n.deco.diff == Some(NodeDiffKind::Removed)
        }));
    }

    // Stage the modified file and commit it (VS Code flow).
    harness.state_mut().git_mut().commit_message = "Tune speed and verify grip".to_owned();
    harness.step();
    harness.get_by_label("Commit All").click();
    wait_for(&mut harness, |app| {
        !app.git().busy
            && app.git().repo.as_ref().is_some_and(|r| {
                r.commits.len() == 5 && r.unstaged.is_empty() && r.staged.is_empty()
            })
    });

    // After commit: top commit is our new commit, working tree is clean, canvas diff is cleared.
    {
        let g = harness.state().git();
        assert_eq!(
            g.repo.as_ref().unwrap().commits[0].subject,
            "Tune speed and verify grip"
        );
        assert!(g.commit_message.is_empty());
        assert!(g.diff.is_empty());
        let view = harness.state().workspace().active().unwrap();
        assert!(
            view.canvas
                .tree()
                .nodes()
                .iter()
                .all(|n| n.deco.diff.is_none())
        );
    }
}

#[test]
fn git_graph_commit_diff_and_compare_on_canvas_and_checkout_reload() {
    let dir = tempfile::tempdir().unwrap();
    let (path, base_hash) = create_branching_bt_repo(dir.path());

    let options = StartOptions {
        open: vec![path.clone()],
        theme: Some(ThemeChoice::Light),
        mode: Some(Mode::Edit),
        connect: None,
    };
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .with_theme(egui::Theme::Light)
        .with_max_steps(64)
        .with_step_dt(1.0 / 30.0)
        .build_eframe(move |cc| FastTickApp::new(cc, options));
    harness.run();

    harness.get_by_label("Git").click();
    wait_until_idle(&mut harness);

    // Switch to Graph tab and select the feature commit (`Add GraspPart action`).
    harness.state_mut().git_mut().sub_tab = GitSubTab::Graph;
    harness.step();
    let feat_hash = harness
        .state()
        .git()
        .repo
        .as_ref()
        .unwrap()
        .commits
        .iter()
        .find(|c| c.subject == "Add GraspPart action")
        .unwrap()
        .hash
        .clone();

    // Load commit detail via GitAction (as clicking the graph row does).
    let ctx = harness.ctx.clone();
    let target = fasttick_app::git::GitTarget::Local {
        dir: dir.path().to_path_buf(),
    };
    harness
        .state_mut()
        .git_mut()
        .start_commit_detail(&ctx, target, feat_hash.clone());
    wait_for(&mut harness, |app| app.git().selected_detail.is_some());

    // Click "Commit Diff" button in the commit details drawer.
    harness.get_by_label("Commit Diff").click();
    wait_for(&mut harness, |app| {
        !app.git().busy && !app.git().diff.items.is_empty()
    });
    assert_eq!(harness.state().git().sub_tab, GitSubTab::TreeDiff);
    assert!(
        harness
            .state()
            .git()
            .diff
            .items
            .iter()
            .any(|i| i.kind == NodeDiffKind::Added && i.summary.contains("grasp_part"))
    );

    // Switch back to Graph, select base commit (`v0.1.0`), and click "Diff on Canvas".
    harness.state_mut().git_mut().sub_tab = GitSubTab::Graph;
    harness.state_mut().git_mut().selected_commit = Some(base_hash.clone());
    harness.step();
    harness.get_by_label("Diff on Canvas").click();
    wait_for(&mut harness, |app| {
        !app.git().busy
            && app.git().compare_mode.is_working_tree()
            && app.git().diff.counts() == (1, 0, 0, 0)
    });

    // Live canvas now shows `grasp_part` highlighted as Added vs `v0.1.0`!
    {
        let view = harness.state().workspace().active().unwrap();
        assert!(
            view.canvas
                .tree()
                .nodes()
                .iter()
                .any(|n| { n.label == "grasp_part" && n.deco.diff == Some(NodeDiffKind::Added) })
        );
    }

    // Checkout `v0.1.0` via the "Checkout" button -> open editor reloads disk file cleanly!
    harness.state_mut().git_mut().sub_tab = GitSubTab::Graph;
    harness.step();
    harness.get_by_label("Checkout").click();
    wait_for(&mut harness, |app| {
        !app.git().busy
            && app
                .git()
                .repo
                .as_ref()
                .is_some_and(|r| r.detached && r.head_hash == base_hash)
    });
    let view = harness.state().workspace().active().unwrap();
    assert!(
        !view
            .canvas
            .tree()
            .nodes()
            .iter()
            .any(|n| n.label == "grasp_part"),
        "Editor should have reloaded v0.1.0 without grasp_part"
    );
}

#[test]
fn git_diff_shows_moved_and_modified_and_toggles_show_original() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _base_hash) = create_branching_bt_repo(dir.path());

    // Move `grasp_part` into a new RetryUntilSuccessful/Sequence wrapper AND edit its port!
    let working = r#"<root BTCPP_format="4" main_tree_to_execute="PickPlace">
  <BehaviorTree ID="PickPlace">
    <Sequence name="root_seq">
      <Action ID="MoveTo" name="move_to_bin" speed="0.25"/>
      <RetryUntilSuccessful num_attempts="3">
        <Sequence name="grasp_wrap">
          <Action ID="GraspPart" name="grasp_part" force="18.0"/>
        </Sequence>
      </RetryUntilSuccessful>
    </Sequence>
  </BehaviorTree>
</root>
"#;
    std::fs::write(&path, working).unwrap();

    let options = StartOptions {
        open: vec![path.clone()],
        theme: Some(ThemeChoice::Light),
        mode: Some(Mode::Edit),
        connect: None,
    };
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .with_theme(egui::Theme::Light)
        .with_max_steps(64)
        .with_step_dt(1.0 / 30.0)
        .build_eframe(move |cc| FastTickApp::new(cc, options));
    harness.run();

    harness.get_by_label("Git").click();
    wait_until_idle(&mut harness);

    // `grasp_part` is classified as MovedAndModified with BOTH move info and port change!
    {
        let view = harness.state().workspace().active().unwrap();
        let grasp = view
            .canvas
            .tree()
            .nodes()
            .iter()
            .find(|n| n.label == "grasp_part")
            .expect("grasp_part must be on canvas");
        assert_eq!(grasp.deco.diff, Some(NodeDiffKind::MovedAndModified));
        assert!(
            grasp
                .diff_details
                .iter()
                .any(|d| d == "moved: root_seq -> grasp_wrap"),
            "expected move info in {:?}",
            grasp.diff_details
        );
        assert!(
            grasp.diff_details.iter().any(|d| d.contains("force")),
            "expected port change in {:?}",
            grasp.diff_details
        );
    }

    // Click "Show Original (HEAD)" on the canvas comparison bar -> renders exact HEAD tree!
    harness.get_by_label("Show Original (HEAD)").click();
    harness.run();
    {
        let view = harness.state().workspace().active().unwrap();
        let nodes = view.canvas.tree().nodes();
        assert!(
            nodes
                .iter()
                .any(|n| n.label == "old_calibrate" && n.deco.diff.is_none()),
            "Original HEAD view should show old_calibrate as a normal node"
        );
        assert!(
            !nodes.iter().any(|n| n.label == "RetryUntilSuccessful"),
            "Original HEAD view must not contain newly added RetryUntilSuccessful"
        );
        let move_node = nodes.iter().find(|n| n.label == "move_to_bin").unwrap();
        assert!(
            move_node
                .ports
                .iter()
                .any(|p| p.name == "speed" && p.value == "0.5"),
            "Original HEAD view must show original speed=0.5"
        );
    }

    // Click "Diff View" on the canvas comparison bar -> returns cleanly to visual diff view!
    harness.get_by_label("Diff View").click();
    harness.run();
    {
        let view = harness.state().workspace().active().unwrap();
        assert!(view.canvas.tree().nodes().iter().any(
            |n| n.label == "grasp_part" && n.deco.diff == Some(NodeDiffKind::MovedAndModified)
        ));
    }
}
