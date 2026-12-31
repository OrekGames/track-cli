//! Reference port for the host contract. It stores canonical domain values
//! directly and records the exact requests received at the adapter boundary.

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde_json::json;

use super::{Contract, Probe};
use crate::domain::*;
use crate::ports::{Backend, Capabilities, CorePort, FilterCaps, GraphPort};

pub(super) const CONTRACT: Contract = Contract {
    open: || Box::new(Recording::new()),
    name: "recording",
    project: "QA",
    default_project: Some("QA"),
    key: "QA-1",
    target: "QA-2",
    created: "QA-3",
    title: "Reference issue",
    todo: "Open",
    active: "In Progress",
    done: "Done",
    field: "Estimate",
    alias: "cost",
    value: 3,
    relations: &[RelationKind::Blocks, RelationKind::BlockedBy],
};

struct Recording {
    caps: Capabilities,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    items: BTreeMap<String, WorkItem>,
    comments: BTreeMap<String, Vec<Comment>>,
    writes: Vec<ResolvedPlanOp>,
    fail: bool,
}

impl Recording {
    fn new() -> Self {
        let mut state = State::default();
        let mut seed = Self::item(CONTRACT.key, CONTRACT.title);
        seed.attributes
            .insert(CONTRACT.field.into(), AttributeValue::int(CONTRACT.value));
        for item in [seed, Self::item(CONTRACT.target, "Destination")] {
            state.items.insert(item.key.clone(), item);
        }
        Self {
            caps: Capabilities {
                backend_kind: CONTRACT.name.into(),
                filter: FilterCaps {
                    text: true,
                    ..Default::default()
                },
                relation_kinds: CONTRACT.relations.iter().cloned().collect(),
                optimistic_locking: true,
                ..Default::default()
            },
            state: Mutex::new(state),
        }
    }

    fn item(key: &str, title: &str) -> WorkItem {
        serde_json::from_value(json!({
            "id": format!("id-{key}"), "key": key, "title": title,
            "project": {"id":"1", "key":CONTRACT.project},
            "status": {"name":CONTRACT.todo, "stage":"todo"},
            "version":"v1",
            "created_at":"2026-01-01T00:00:00Z",
            "updated_at":"2026-01-01T00:00:00Z"
        }))
        .unwrap()
    }
}

impl Probe for Recording {
    fn writes(&self) -> Vec<ResolvedPlanOp> {
        self.state.lock().unwrap().writes.clone()
    }

    fn fail_after_checkpoint(&self) {
        self.state.lock().unwrap().fail = true;
    }
}

impl Backend for Recording {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn as_graph(&self) -> Option<&dyn GraphPort> {
        Some(self)
    }
}

impl CorePort for Recording {
    fn identity(&self) -> DomainResult<Option<ActorRef>> {
        Ok(None)
    }
    fn web_url(&self, _: Option<&str>) -> DomainResult<String> {
        unreachable!()
    }
    fn list_projects(&self) -> DomainResult<Vec<Project>> {
        Ok(vec![self.get_project(CONTRACT.project)?])
    }
    fn get_project(&self, key: &str) -> DomainResult<Project> {
        Ok(Project {
            id: "1".into(),
            key: self.resolve_project_key(key)?,
            name: "Quality".into(),
            description: None,
        })
    }
    fn resolve_project_key(&self, key: &str) -> DomainResult<String> {
        if key != CONTRACT.project && key != "1" {
            return Err(DomainError::ProjectNotFound(key.into()));
        }
        Ok(CONTRACT.project.into())
    }
    fn project_schema(&self, key: &str) -> DomainResult<ProjectSchema> {
        let project = self.resolve_project_key(key)?;
        Ok(serde_json::from_value(json!({
            "project_key":project, "exhaustive_fields":true, "status_field_name":"Status",
            "states":[
                {"name":CONTRACT.todo,"stage":"todo","ordinal":0,"is_default_for_stage":true},
                {"name":CONTRACT.active,"stage":"in_progress","ordinal":1,"is_default_for_stage":true},
                {"name":CONTRACT.done,"stage":"done","ordinal":2,"is_default_for_stage":true}
            ],
            "fields":[{"id":"field-1","name":CONTRACT.field,"aliases":[CONTRACT.alias],"value_type":"number"}]
        })).unwrap())
    }
    fn list_labels(&self, _: Option<&str>) -> DomainResult<Vec<LabelRef>> {
        Ok(vec![])
    }

    fn get_item(&self, key: &str) -> DomainResult<WorkItem> {
        self.state
            .lock()
            .unwrap()
            .items
            .get(key)
            .cloned()
            .ok_or_else(|| DomainError::ItemNotFound(key.into()))
    }

    fn search_items(&self, query: &QueryInput, _: PageReq) -> DomainResult<Page<WorkItem>> {
        let QueryInput::Filter(filter) = query else {
            panic!("expected structured search")
        };
        assert_eq!(filter.project.as_deref(), Some(CONTRACT.project));
        assert_eq!(filter.text.as_deref(), Some(CONTRACT.title));
        assert!(
            filter.milestone.is_none(),
            "unsupported filter reached search port"
        );
        Ok(Page::from_items(vec![self.get_item(CONTRACT.key)?]))
    }

    fn count_items(&self, _: &QueryInput) -> DomainResult<Option<u64>> {
        Ok(None)
    }

    fn create_item(&self, cmd: &CreateWorkItem) -> DomainResult<WorkItem> {
        let mut item = Self::item(CONTRACT.created, &cmd.title);
        item.attributes.clone_from(&cmd.attributes);
        let mut state = self.state.lock().unwrap();
        assert!(
            state.items.insert(item.key.clone(), item.clone()).is_none(),
            "duplicate create"
        );
        state.writes.push(ResolvedPlanOp::CreateItem {
            ref_name: None,
            command: cmd.clone(),
        });
        Ok(item)
    }

    fn create_item_with_checkpoint(
        &self,
        cmd: &CreateWorkItem,
        existing: Option<&str>,
        checkpoint: &mut dyn FnMut(&str) -> DomainResult<()>,
    ) -> DomainResult<WorkItem> {
        if let Some(key) = existing {
            return self.get_item(key);
        }
        let item = self.create_item(cmd)?;
        checkpoint(&item.key)?;
        if std::mem::take(&mut self.state.lock().unwrap().fail) {
            return Err(DomainError::PartialCreate {
                key: item.key,
                step: "follow-up",
                message: "interrupted".into(),
            });
        }
        Ok(item)
    }

    fn patch_item(&self, key: &str, patch: &WorkItemPatch) -> DomainResult<WorkItem> {
        let mut item = self.get_item(key)?;
        check_expected_version(
            patch.expected_version.as_deref(),
            item.version.as_deref(),
            key,
        )?;
        if let Some(title) = &patch.title {
            item.title.clone_from(title);
        }
        for (name, value) in &patch.attributes {
            if let Some(value) = value {
                item.attributes.insert(name.clone(), value.clone());
            } else {
                item.attributes.remove(name);
            }
        }
        let mut state = self.state.lock().unwrap();
        state.items.insert(key.into(), item.clone());
        state.writes.push(ResolvedPlanOp::PatchItem {
            key: key.into(),
            patch: patch.clone(),
        });
        Ok(item)
    }

    fn transition_item(&self, key: &str, req: &TransitionRequest) -> DomainResult<WorkItem> {
        let mut item = self.get_item(key)?;
        let schema = self.project_schema(&item.project.key)?;
        let status = schema.resolve_transition_target(&req.target, None).unwrap();
        item.status = WorkflowStatus {
            name: status.name.clone(),
            stage: status.stage,
        };
        let mut state = self.state.lock().unwrap();
        state.items.insert(key.into(), item.clone());
        state.writes.push(ResolvedPlanOp::TransitionItem {
            key: key.into(),
            request: req.clone(),
        });
        Ok(item)
    }

    fn list_comments(&self, key: &str, _: PageReq) -> DomainResult<Page<Comment>> {
        Ok(Page::from_items(
            self.state
                .lock()
                .unwrap()
                .comments
                .get(key)
                .cloned()
                .unwrap_or_default(),
        ))
    }

    fn add_comment(&self, key: &str, body: &str) -> DomainResult<Comment> {
        self.get_item(key)?;
        let mut state = self.state.lock().unwrap();
        let comment = Comment {
            id: "c1".into(),
            body: body.into(),
            author: None,
            created_at: None,
        };
        state
            .comments
            .entry(key.into())
            .or_default()
            .push(comment.clone());
        state.writes.push(ResolvedPlanOp::Comment {
            key: key.into(),
            body: body.into(),
        });
        Ok(comment)
    }
}

impl GraphPort for Recording {
    fn supports_custom_relations(&self) -> bool {
        false
    }
    fn list_link_types(&self) -> DomainResult<Vec<LinkTypeDef>> {
        Ok(vec![])
    }
    fn list_relations(&self, _: &str) -> DomainResult<Vec<Relation>> {
        Ok(vec![])
    }
    fn add_relation(&self, from: &str, kind: &RelationKind, to: &str) -> DomainResult<()> {
        self.get_item(from)?;
        self.get_item(to)?;
        self.state
            .lock()
            .unwrap()
            .writes
            .push(ResolvedPlanOp::Link {
                from: from.into(),
                kind: kind.clone(),
                to: to.into(),
            });
        Ok(())
    }
    fn remove_relation(&self, _: &str, _: &str) -> DomainResult<()> {
        unreachable!()
    }
}
