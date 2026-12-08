//! State-file writer: the daemon persists [`NodeState`] as JSON so the
//! console can render reports without talking to the node.

use std::fs;
use std::path::Path;
use vminer_proto::NodeState;

/// Write `state_dir/<node_id>.json` atomically (tmp file + rename), so a
/// concurrent console never observes a partial file.
pub fn write(state_dir: &Path, state: &NodeState) -> Result<(), std::io::Error> {
    fs::create_dir_all(state_dir)?;
    let final_path = state_dir.join(format!("{}.json", state.node_id.to_hex()));
    let tmp_path = state_dir.join(format!("{}.json.tmp", state.node_id.to_hex()));
    let json = serde_json::to_string_pretty(state)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp_path, json)?;
    fs::rename(&tmp_path, &final_path)?;
    Ok(())
}

/// Read every `*.json` state file in `state_dir`, sorted by node id.
pub fn read_all(state_dir: &Path) -> Vec<NodeState> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(state_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(state) = serde_json::from_str::<NodeState>(&text) {
                out.push(state);
            }
        }
    }
    out.sort_by(|a, b| a.node_id.cmp(&b.node_id));
    out
}
