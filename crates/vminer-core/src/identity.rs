//! Persistent node identity: one `NodeId` per state directory.

use std::fs;
use std::path::Path;
use vminer_proto::NodeId;

/// Load the node id from `<state_dir>/node_id.txt`, creating and persisting
/// a fresh one on first start.
pub fn load_or_create(state_dir: &Path) -> Result<NodeId, std::io::Error> {
    fs::create_dir_all(state_dir)?;
    let path = state_dir.join("node_id.txt");
    if let Ok(text) = fs::read_to_string(&path) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return trimmed
                .parse::<NodeId>()
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e));
        }
    }
    let id = NodeId::random();
    fs::write(&path, id.to_hex())?;
    Ok(id)
}
