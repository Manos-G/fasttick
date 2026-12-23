//! Headless UI tests for the optional right-side Agent panel, embedded
//! Streamable HTTP MCP bridge, visual canvas diff overlay, and Manual/Auto
//! approve & revert workflows.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::thread;
use std::time::Duration;

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use fasttick_app::agent::ApprovalMode;
use fasttick_app::app::{FastTickApp, Mode, StartOptions};
use fasttick_app::canvas::NodeSource;
use fasttick_app::dock;
use fasttick_app::theme::ThemeChoice;
use fasttick_core::diff::NodeDiffKind;
use serde_json::{Value, json};

/// Sends an HTTP POST `/mcp` on a background thread while stepping the egui
/// harness so the UI thread drains the MCP bridge channel.
fn mcp_call(
    harness: &mut Harness<'static, FastTickApp>,
    addr: SocketAddr,
    token: &str,
    name: &str,
    arguments: Value,
) -> Value {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments }
    })
    .to_string();
    let token = token.to_owned();
    let handle = thread::spawn(move || {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        write!(
            stream,
            "POST /mcp HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
        stream.flush().unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        let (_, resp_body) = raw.split_once("\r\n\r\n").unwrap();
        let v: Value = serde_json::from_str(resp_body).unwrap();
        assert_eq!(v["result"]["isError"], false, "MCP error: {v}");
        let text = v["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str::<Value>(text).unwrap()
    });
    for _ in 0..200 {
        harness.step();
        if handle.is_finished() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let result = handle.join().expect("MCP request thread panicked");
    harness.run();
    result
}

#[test]
fn agent_panel_mcp_edit_shows_visual_diff_and_supports_reject_and_accept_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("robot_task.xml");
    let initial = r#"<root BTCPP_format="4" main_tree_to_execute="Main">
  <BehaviorTree ID="Main">
    <Sequence name="root_seq">
      <Action ID="MoveTo" name="move_step" speed="0.5"/>
      <Action ID="DropMe" name="old_step"/>
    </Sequence>
  </BehaviorTree>
</root>
"#;
    std::fs::write(&path, initial).unwrap();

    let options = StartOptions {
        open: vec![path.clone()],
        theme: Some(ThemeChoice::Light),
        mode: Some(Mode::Edit),
        connect: None,
    };
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1400.0, 900.0))
        .with_theme(egui::Theme::Light)
        .with_max_steps(64)
        .with_step_dt(1.0 / 30.0)
        .build_eframe(move |cc| FastTickApp::new(cc, options));
    harness.run();

    // Agent panel is optional (closed by default).
    assert!(!dock::contains(
        harness.state().dock(Mode::Edit),
        dock::Tab::Agent
    ));

    // Click the top-bar "Agent" toggle to open it on the right.
    harness.get_by_label("Agent").click();
    harness.run();
    assert!(dock::contains(
        harness.state().dock(Mode::Edit),
        dock::Tab::Agent
    ));

    // Start the embedded MCP server.
    let ctx = harness.ctx.clone();
    let (_, token) = harness
        .state_mut()
        .agent_mut()
        .ensure_mcp_server(&ctx)
        .unwrap();
    let url = harness.state().agent().mcp_url().unwrap();
    let addr: SocketAddr = url
        .strip_prefix("http://")
        .unwrap()
        .strip_suffix("/mcp")
        .unwrap()
        .parse()
        .unwrap();
    harness.run();

    // Fetch tree via MCP and perform an atomic edit: modify port, delete node, add node.
    let tree = mcp_call(&mut harness, addr, &token, "get_tree", json!({}));
    let seq_id = tree["roots"][0]["node_id"].as_u64().unwrap();
    let move_id = tree["roots"][0]["children"][0]["node_id"].as_u64().unwrap();
    let drop_id = tree["roots"][0]["children"][1]["node_id"].as_u64().unwrap();

    let edit = mcp_call(
        &mut harness,
        addr,
        &token,
        "batch_edit",
        json!({
            "label": "Slow down move and replace old_step",
            "ops": [
                { "op": "set_port", "node_id": move_id, "port": "speed", "value": "0.2" },
                { "op": "delete_nodes", "node_ids": [drop_id] },
                { "op": "add_node", "parent_node_id": seq_id, "type_id": "AlwaysSuccess", "name": "finish" }
            ]
        }),
    );
    assert_eq!(edit["diff_counts"]["added"], 1);
    assert_eq!(edit["diff_counts"]["modified"], 1);
    assert_eq!(edit["diff_counts"]["removed"], 1);

    // Canvas displays all three visual diff markers including the red ghost card.
    {
        let view = harness.state().workspace().active().unwrap();
        let ctree = view.canvas.tree();
        let added = ctree
            .nodes()
            .iter()
            .find(|n| n.label == "finish")
            .expect("added node on canvas");
        assert_eq!(added.deco.diff, Some(NodeDiffKind::Added));

        let modified = ctree
            .nodes()
            .iter()
            .find(|n| n.label == "move_step")
            .expect("modified node on canvas");
        assert_eq!(modified.deco.diff, Some(NodeDiffKind::Modified));
        assert!(
            modified
                .diff_details
                .iter()
                .any(|d| d.contains("speed") && d.contains("0.5") && d.contains("0.2")),
            "{:?}",
            modified.diff_details
        );

        let ghost = ctree
            .nodes()
            .iter()
            .find(|n| matches!(n.source, NodeSource::DiffGhost(_)))
            .expect("removed ghost card on canvas");
        assert_eq!(ghost.label, "old_step");
        assert_eq!(ghost.deco.diff, Some(NodeDiffKind::Removed));
    }

    // Changes tab and XML Diff tab render cleanly.
    harness.get_by_label("Changes (3)").click();
    harness.run();
    harness.get_by_label_contains("Modified move_step");
    harness.get_by_label("XML Diff").click();
    harness.run();
    harness.get_by_label("Copy unified diff");

    // Manual approve: save via MCP is blocked until user accepts.
    let save_res = mcp_call(&mut harness, addr, &token, "save", json!({}));
    assert_eq!(save_res["staged_for_approval"], true);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), initial);

    // Clicking Reject reverts memory to exact baseline and clears diff overlay.
    harness
        .get_by_role_and_label(Role::Button, "Reject")
        .click();
    harness.run();
    {
        let view = harness.state().workspace().active().unwrap();
        let doc = harness.state().workspace().doc(view.doc).unwrap();
        let xml = doc.editor.as_ref().unwrap().file().unwrap().to_xml_string();
        assert_eq!(xml, initial);
        assert!(
            view.canvas
                .tree()
                .nodes()
                .iter()
                .all(|n| n.deco.diff.is_none())
        );
    }

    // Now make an edit and click Accept & Save -> writes to disk!
    let tree = mcp_call(&mut harness, addr, &token, "get_tree", json!({}));
    let move_id = tree["roots"][0]["children"][0]["node_id"].as_u64().unwrap();
    mcp_call(
        &mut harness,
        addr,
        &token,
        "batch_edit",
        json!({
            "label": "Tune speed",
            "ops": [{ "op": "set_port", "node_id": move_id, "port": "speed", "value": "0.25" }]
        }),
    );
    harness
        .get_by_role_and_label(Role::Button, "Accept & Save")
        .click();
    harness.run();

    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(on_disk.contains(r#"speed="0.25""#), "{on_disk}");
    assert!(harness.state().agent().review.is_none());
}

#[test]
fn agent_panel_auto_mode_saves_and_reverts_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auto_task.xml");
    let initial = r#"<root BTCPP_format="4" main_tree_to_execute="Main">
  <BehaviorTree ID="Main">
    <Sequence name="root_seq">
      <Action ID="MoveTo" name="move_step" speed="0.5"/>
    </Sequence>
  </BehaviorTree>
</root>
"#;
    std::fs::write(&path, initial).unwrap();

    let options = StartOptions {
        open: vec![path.clone()],
        theme: Some(ThemeChoice::Light),
        mode: Some(Mode::Edit),
        connect: None,
    };
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1400.0, 900.0))
        .with_theme(egui::Theme::Light)
        .with_max_steps(64)
        .with_step_dt(1.0 / 30.0)
        .build_eframe(move |cc| FastTickApp::new(cc, options));
    harness.run();

    harness.get_by_label("Agent").click();
    harness.run();
    harness.state_mut().agent_mut().approval_mode = ApprovalMode::Auto;
    let ctx = harness.ctx.clone();
    let (_, token) = harness
        .state_mut()
        .agent_mut()
        .ensure_mcp_server(&ctx)
        .unwrap();
    let url = harness.state().agent().mcp_url().unwrap();
    let addr: SocketAddr = url
        .strip_prefix("http://")
        .unwrap()
        .strip_suffix("/mcp")
        .unwrap()
        .parse()
        .unwrap();
    harness.run();

    let tree = mcp_call(&mut harness, addr, &token, "get_tree", json!({}));
    let move_id = tree["roots"][0]["children"][0]["node_id"].as_u64().unwrap();
    mcp_call(
        &mut harness,
        addr,
        &token,
        "batch_edit",
        json!({
            "ops": [{ "op": "set_port", "node_id": move_id, "port": "speed", "value": "0.9" }]
        }),
    );
    let saved = mcp_call(&mut harness, addr, &token, "save", json!({}));
    assert_eq!(saved["saved"], true);
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains(r#"speed="0.9""#)
    );

    // Clicking Revert restores both memory and the file on disk.
    harness
        .get_by_role_and_label(Role::Button, "Revert")
        .click();
    harness.run();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), initial);
}
