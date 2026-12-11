pub mod flow;
pub mod intel;
pub mod github_hub;
pub use flow::*;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use tokio::sync::RwLock;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgeNode {
    pub id: String,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub links: Vec<String>,     // Raw [[wiki-links]]: note titles or IDs
    pub backlinks: Vec<String>, // IDs of nodes linking to this
    pub created_at: String,
    pub updated_at: String,
    pub source: String, // 'manual' | 'import' | 'chat_auto'
    pub file_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgeGraph {
    pub nodes: Vec<KnowledgeNode>,
    pub edges: Vec<GraphEdge>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphEdge {
    pub source: String,
    pub target: String,
    pub weight: f64,
}

pub struct KnowledgeBase {
    store_dir: PathBuf,
    nodes: RwLock<HashMap<String, KnowledgeNode>>,
}

impl KnowledgeBase {
    pub fn new(store_dir: PathBuf) -> Self {
        std::fs::create_dir_all(&store_dir).ok();
        Self { store_dir, nodes: RwLock::new(HashMap::new()) }
    }

    pub async fn load(&self) {
        {
            let mut nodes = self.nodes.write().await;
            nodes.clear();
            if let Ok(entries) = std::fs::read_dir(&self.store_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) == Some("json") {
                        if let Ok(data) = std::fs::read_to_string(&path) {
                            if let Ok(node) = serde_json::from_str::<KnowledgeNode>(&data) {
                                nodes.insert(node.id.clone(), node);
                            }
                        }
                    }
                }
            }
        }
        self.rebuild_backlinks().await;
    }

    fn resolved_edges(nodes: &HashMap<String, KnowledgeNode>) -> Vec<GraphEdge> {
        let mut titles = HashMap::<&str, &str>::new();
        for node in nodes.values() {
            // Resolve duplicate titles consistently across reloads.
            titles
                .entry(&node.title)
                .and_modify(|id| *id = (*id).min(&node.id))
                .or_insert(&node.id);
        }
        let mut edges = Vec::new();
        for node in nodes.values() {
            for link in &node.links {
                let target = nodes
                    .get(link)
                    .map(|n| n.id.as_str())
                    .or_else(|| titles.get(link.as_str()).copied());
                if let Some(id) = target {
                    edges.push(GraphEdge {
                        source: node.id.clone(),
                        target: id.to_owned(),
                        weight: 1.0,
                    });
                }
            }
        }
        edges
    }

    async fn rebuild_backlinks(&self) {
        let mut nodes = self.nodes.write().await;
        let edges = Self::resolved_edges(&nodes);
        for node in nodes.values_mut() {
            node.backlinks.clear();
        }
        for edge in edges {
            if let Some(node) = nodes.get_mut(&edge.target) {
                node.backlinks.push(edge.source);
            }
        }
    }

    pub async fn add_node(&self, node: KnowledgeNode) -> Result<(), String> {
        let file_path = self.store_dir.join(format!("{}.json", node.id));
        let data = serde_json::to_string_pretty(&node).map_err(|e| e.to_string())?;
        std::fs::write(&file_path, data).map_err(|e| e.to_string())?;
        self.nodes.write().await.insert(node.id.clone(), node);
        self.rebuild_backlinks().await;
        Ok(())
    }

    pub async fn delete_node(&self, id: &str) -> Result<(), String> {
        let file_path = self.store_dir.join(format!("{}.json", id));
        std::fs::remove_file(file_path).ok();
        self.nodes.write().await.remove(id);
        self.rebuild_backlinks().await;
        Ok(())
    }

    pub async fn get_node(&self, id: &str) -> Option<KnowledgeNode> {
        self.nodes.read().await.get(id).cloned()
    }

    pub async fn list_nodes(&self) -> Vec<KnowledgeNode> {
        self.nodes.read().await.values().cloned().collect()
    }

    pub async fn search(&self, query: &str) -> Vec<KnowledgeNode> {
        let q = query.to_lowercase();
        self.nodes.read().await.values()
            .filter(|n| n.title.to_lowercase().contains(&q)
                || n.content.to_lowercase().contains(&q)
                || n.tags.iter().any(|t| t.to_lowercase().contains(&q)))
            .cloned()
            .collect()
    }

    pub async fn get_graph(&self) -> KnowledgeGraph {
        let nodes = self.nodes.read().await;
        let node_list: Vec<KnowledgeNode> = nodes.values().cloned().collect();
        let edges = Self::resolved_edges(&nodes);
        KnowledgeGraph {
            nodes: node_list,
            edges,
        }
    }

    pub async fn import_markdown(&self, file_path: &str, content: &str) -> Result<String, String> {
        let id = uuid::Uuid::new_v4().to_string();
        let now = chrono::Utc::now().to_rfc3339();
        let file_name = std::path::Path::new(file_path)
            .file_stem().and_then(|s| s.to_str()).unwrap_or("untitled");

        // Extract wiki-links [[Title]]
        let mut links = Vec::new();
        for cap in regex::Regex::new(r"\[\[([^\]]+)\]\]").unwrap().captures_iter(content) {
            if let Some(m) = cap.get(1) {
                links.push(m.as_str().to_string());
            }
        }
        // Extract tags #tag
        let mut tags = Vec::new();
        for cap in regex::Regex::new(r"#([a-zA-Z0-9_\-一-鿿]+)").unwrap().captures_iter(content) {
            if let Some(m) = cap.get(1) {
                tags.push(m.as_str().to_string());
            }
        }
        let node = KnowledgeNode {
            id: id.clone(),
            title: file_name.to_string(),
            content: content.to_string(),
            tags,
            links,
            backlinks: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
            source: "import".to_string(),
            file_path: Some(file_path.to_string()),
        };
        self.add_node(node).await?;
        Ok(id)
    }
}

pub use self::flow::KnowledgeFlow;
pub use self::intel::ProjectIntel;
pub use self::intel::{ProjectProfile, FusionSuggestion, SkillBlueprint};
pub use self::github_hub::GitHubHub;

pub struct FlowEngine {
    pub flow: KnowledgeFlow,
}

pub struct IntelEngine {
    pub intel: ProjectIntel,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn imported_title_link_connects_only_existing_notes() {
        let dir = tempfile::tempdir().unwrap();
        let kb = KnowledgeBase::new(dir.path().to_owned());
        let target = kb
            .import_markdown("部署清单.md", "Checklist")
            .await
            .unwrap();
        let source = kb
            .import_markdown("handover.md", "See [[部署清单]] and [[missing]].")
            .await
            .unwrap();
        kb.load().await;
        let graph = kb.get_graph().await;
        assert_eq!(graph.edges.len(), 1);
        assert_eq!(graph.edges[0].source, source);
        assert_eq!(graph.edges[0].target, target);
        assert_eq!(kb.get_node(&target).await.unwrap().backlinks, [source]);
    }
}
