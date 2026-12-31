//! A fictional shop floor tracker. A job has a production phase, an optional
//! integer batch size and a list of notes. A prerequisite has one stored direction.

use std::collections::BTreeMap;
use std::sync::Mutex;

use chrono::{DateTime, Utc};

use super::{Contract, Probe};
use crate::domain::{
    RelationKind::{BlockedBy, Blocks},
    ResolvedPlanOp as Op, *,
};
use crate::ports::{Backend, Capabilities, CorePort, FilterCaps, GraphPort, IssuePolicy};

pub(super) const CONTRACT: Contract = Contract {
    open: || Box::new(Kiln::open()),
    name: "kiln",
    project: "YARD",
    default_project: None,
    key: "jar~1a",
    target: "jar~1b",
    created: "jar~1c",
    title: "Calibrate pyrometer",
    todo: "Queued",
    active: "Building",
    done: "Shipped",
    field: "Batch size",
    alias: "pieces",
    value: 24,
    relations: &[Blocks, BlockedBy],
};

const BATCH: &str = "Batch size";
const PHASES: [(&str, StageCategory); 3] = [
    ("Queued", StageCategory::Todo),
    ("Building", StageCategory::InProgress),
    ("Shipped", StageCategory::Done),
];

fn phase(target: &TransitionTarget) -> DomainResult<usize> {
    PHASES
        .iter()
        .position(|(name, stage)| match target {
            TransitionTarget::StatusName(s) => name.eq_ignore_ascii_case(s),
            TransitionTarget::Stage { stage: s } => s == stage,
        })
        .ok_or_else(|| DomainError::InvalidInput(format!("Unknown phase {target:?}")))
}

fn check_extras<T>(attributes: &BTreeMap<String, T>, writes: &[(&str, bool)]) -> DomainResult<()> {
    let extra = writes
        .iter()
        .find_map(|(name, present)| present.then_some(*name))
        .or_else(|| {
            attributes
                .keys()
                .map(String::as_str)
                .find(|name| *name != BATCH)
        });
    if let Some(field) = extra {
        return Err(DomainError::Unsupported(format!(
            "Kiln jobs do not support {field}"
        )));
    }
    Ok(())
}

fn pieces(value: &AttributeValue) -> DomainResult<i64> {
    if let AttributeValue::Number(number) = value
        && let Some(n) = number.as_i64()
    {
        return Ok(n);
    }
    Err(DomainError::InvalidInput(
        "Batch size must be an integer".into(),
    ))
}

fn project() -> Project {
    Project {
        id: "shop/42".into(),
        key: "YARD".into(),
        name: "Kiln yard".into(),
        description: None,
    }
}

#[derive(Default)]
struct Job {
    caption: String,
    instructions: Option<String>,
    phase: usize,
    pieces: Option<i64>,
    notes: Vec<String>,
    revision: u64,
    created: DateTime<Utc>,
    changed: DateTime<Utc>,
}

impl Job {
    fn read(&self, key: &str) -> WorkItem {
        let (name, stage) = PHASES[self.phase];
        let shop = project();
        WorkItem {
            id: format!("job/{key}"),
            key: key.into(),
            project: ProjectRef {
                id: shop.id,
                key: shop.key,
                name: Some(shop.name),
            },
            title: self.caption.clone(),
            body: self.instructions.clone(),
            body_lossy: false,
            status: WorkflowStatus {
                name: name.into(),
                stage,
            },
            attributes: self
                .pieces
                .map(|n| (BATCH.into(), AttributeValue::int(n)))
                .into_iter()
                .collect(),
            version: Some(self.revision.to_string()),
            kind: None,
            milestone: None,
            priority: None,
            assignees: vec![],
            labels: vec![],
            parent_key: None,
            url: Some(format!("https://kiln.invalid/{key}")),
            created_at: self.created,
            updated_at: self.changed,
            resolved_at: stage.is_terminal().then_some(self.changed),
        }
    }

    fn note(&self, index: usize) -> Comment {
        Comment {
            id: index.to_string(),
            body: self.notes[index].clone(),
            author: None,
            created_at: None,
        }
    }
}

#[derive(Default)]
struct Shop {
    jobs: BTreeMap<String, Job>,
    prerequisites: Vec<(String, String)>,
    commits: Vec<Op>,
    interrupt: bool,
}

impl Shop {
    fn insert(&mut self, mut job: Job) -> WorkItem {
        let key = format!("jar~{:x}", 0x1a + self.jobs.len());
        job.created = Utc::now();
        job.changed = job.created;
        self.jobs.entry(key.clone()).or_insert(job).read(&key)
    }

    fn job(&self, key: &str) -> DomainResult<&Job> {
        self.jobs
            .get(key)
            .ok_or_else(|| DomainError::ItemNotFound(key.into()))
    }

    fn revise(
        &mut self,
        key: &str,
        expected: Option<&str>,
        op: Op,
        edit: impl FnOnce(&mut Job),
    ) -> DomainResult<WorkItem> {
        let job = self
            .jobs
            .get_mut(key)
            .ok_or_else(|| DomainError::ItemNotFound(key.into()))?;
        check_expected_version(expected, Some(&job.revision.to_string()), key)?;
        edit(job);
        job.revision += 1;
        job.changed = Utc::now();
        self.commits.push(op);
        Ok(job.read(key))
    }
}

struct Kiln {
    shop: Mutex<Shop>,
    caps: Capabilities,
}

impl Kiln {
    fn open() -> Self {
        let mut shop = Shop::default();
        shop.insert(Job {
            caption: "Calibrate pyrometer".into(),
            pieces: Some(24),
            ..Default::default()
        });
        shop.insert(Job {
            caption: "Check seals".into(),
            ..Default::default()
        });
        Self {
            shop: Mutex::new(shop),
            caps: Capabilities {
                backend_kind: "kiln".into(),
                filter: FilterCaps {
                    text: true,
                    ..Default::default()
                },
                optimistic_locking: true,
                relation_kinds: [Blocks, BlockedBy].into(),
                ..Default::default()
            },
        }
    }
}

impl Probe for Kiln {
    fn writes(&self) -> Vec<Op> {
        self.shop.lock().unwrap().commits.clone()
    }

    fn fail_after_checkpoint(&self) {
        self.shop.lock().unwrap().interrupt = true;
    }
}

impl Backend for Kiln {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    fn issue_policy(&self) -> IssuePolicy {
        IssuePolicy {
            kind_read_only: Some("Kiln jobs do not support kinds"),
            priority_read_only: Some("Kiln jobs do not support priorities"),
            milestone_read_only: Some("Kiln jobs do not support milestones"),
            ..Default::default()
        }
    }

    fn validate_patch_target(&self, _: &str, patch: &WorkItemPatch) -> DomainResult<()> {
        self.issue_policy().check_patch(patch)?;
        check_extras(
            &patch.attributes,
            &[
                ("assignees", !patch.assignees.is_unchanged()),
                ("labels", !patch.labels.is_unchanged()),
                ("parent", !patch.parent_key.is_unchanged()),
            ],
        )
    }

    fn as_graph(&self) -> Option<&dyn GraphPort> {
        Some(self)
    }
}

impl CorePort for Kiln {
    fn identity(&self) -> DomainResult<Option<ActorRef>> {
        Ok(None)
    }

    fn web_url(&self, key: Option<&str>) -> DomainResult<String> {
        Ok(format!("https://kiln.invalid/{}", key.unwrap_or_default()))
    }

    fn list_projects(&self) -> DomainResult<Vec<Project>> {
        Ok(vec![project()])
    }

    fn get_project(&self, identifier: &str) -> DomainResult<Project> {
        let shop = project();
        if identifier == shop.id || shop.key.eq_ignore_ascii_case(identifier) {
            Ok(shop)
        } else {
            Err(DomainError::ProjectNotFound(identifier.into()))
        }
    }

    fn resolve_project_key(&self, identifier: &str) -> DomainResult<String> {
        Ok(self.get_project(identifier)?.key)
    }

    fn project_schema(&self, key: &str) -> DomainResult<ProjectSchema> {
        Ok(ProjectSchema {
            project_key: self.resolve_project_key(key)?,
            is_project_independent: false,
            exhaustive_fields: true,
            status_field_name: "Phase".into(),
            states: PHASES
                .into_iter()
                .enumerate()
                .map(|(i, (name, stage))| StatusSchemaDef {
                    name: name.into(),
                    aliases: vec![],
                    stage,
                    ordinal: i as i32,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: vec![],
                })
                .collect(),
            fields: vec![FieldSchemaDef {
                id: "units".into(),
                name: BATCH.into(),
                aliases: vec!["pieces".into()],
                value_type: FieldValueType::Number,
                required_on_create: false,
                read_only_hint: None,
                allowed_values: vec![],
                values_exhaustive: false,
            }],
            priorities: vec![],
            kinds: vec![],
            assignable_users: vec![],
            server_templates: vec![],
        })
    }

    fn list_labels(&self, _: Option<&str>) -> DomainResult<Vec<LabelRef>> {
        Ok(vec![])
    }

    fn get_item(&self, key: &str) -> DomainResult<WorkItem> {
        Ok(self.shop.lock().unwrap().job(key)?.read(key))
    }

    fn search_items(&self, query: &QueryInput, page: PageReq) -> DomainResult<Page<WorkItem>> {
        let (project, text, sort) = match query {
            QueryInput::Filter(f) => {
                let unsupported = FilterSpec {
                    project: None,
                    text: None,
                    sort: None,
                    ..(**f).clone()
                };
                if !unsupported.is_empty() {
                    return Err(DomainError::UnsupportedFilter(
                        "Only project and text filters are available".into(),
                    ));
                }
                (
                    f.project.as_deref(),
                    f.text.as_deref().unwrap_or_default(),
                    f.sort,
                )
            }
            QueryInput::Native { query, project } => (project.as_deref(), query.as_str(), None),
        };
        if let Some(project) = project {
            self.get_project(project)?;
        }
        let text = text.to_lowercase();
        let mut items: Vec<_> = self
            .shop
            .lock()
            .unwrap()
            .jobs
            .iter()
            .filter(|(_, job)| contains_ignore_case(&job.caption, &text))
            .map(|(key, job)| job.read(key))
            .collect();
        match sort {
            Some(SortOrder::CreatedDesc) => {
                items.sort_by_key(|item| std::cmp::Reverse(item.created_at))
            }
            Some(SortOrder::UpdatedDesc) => {
                items.sort_by_key(|item| std::cmp::Reverse(item.updated_at))
            }
            Some(SortOrder::PriorityDesc) => {
                return Err(DomainError::UnsupportedFilter("priority".into()));
            }
            None => {}
        }
        Ok(Page::paginate_vec(
            items,
            parse_offset_cursor(page.cursor.as_deref())?,
            page.limit,
        ))
    }

    fn count_items(&self, query: &QueryInput) -> DomainResult<Option<u64>> {
        Ok(self.search_items(query, PageReq::new(1))?.total)
    }

    fn create_item(&self, cmd: &CreateWorkItem) -> DomainResult<WorkItem> {
        self.issue_policy().check_create(cmd)?;
        check_extras(
            &cmd.attributes,
            &[
                ("assignees", !cmd.assignees.is_empty()),
                ("labels", !cmd.labels.is_empty()),
                ("parent", cmd.parent_key.is_some()),
            ],
        )?;
        self.get_project(&cmd.project_key)?;
        let job = Job {
            caption: cmd.title.clone(),
            instructions: cmd.body.clone(),
            phase: cmd
                .initial_status
                .as_ref()
                .map(phase)
                .transpose()?
                .unwrap_or_default(),
            pieces: cmd.attributes.get(BATCH).map(pieces).transpose()?,
            ..Default::default()
        };
        let mut shop = self.shop.lock().unwrap();
        let item = shop.insert(job);
        shop.commits.push(Op::CreateItem {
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
        let partial = |step, message| DomainError::PartialCreate {
            key: item.key.clone(),
            step,
            message,
        };
        checkpoint(&item.key).map_err(|err| partial("checkpoint", err.to_string()))?;
        if std::mem::take(&mut self.shop.lock().unwrap().interrupt) {
            return Err(partial("schedule", "Scheduler unavailable".into()));
        }
        Ok(item)
    }

    fn patch_item(&self, key: &str, patch: &WorkItemPatch) -> DomainResult<WorkItem> {
        self.validate_patch_target(key, patch)?;
        let batch = match patch.attributes.get(BATCH) {
            Some(Some(value)) => Patch::Set(pieces(value)?),
            Some(None) => Patch::Clear,
            None => Patch::Unchanged,
        };
        let op = Op::PatchItem {
            key: key.into(),
            patch: patch.clone(),
        };
        self.shop
            .lock()
            .unwrap()
            .revise(key, patch.expected_version.as_deref(), op, |job| {
                if let Some(title) = &patch.title {
                    job.caption.clone_from(title);
                }
                if let Some(body) = patch.body.apply(job.instructions.as_deref()) {
                    job.instructions = body;
                }
                match batch {
                    Patch::Set(count) => job.pieces = Some(count),
                    Patch::Clear => job.pieces = None,
                    Patch::Unchanged => {}
                }
            })
    }

    fn transition_item(&self, key: &str, req: &TransitionRequest) -> DomainResult<WorkItem> {
        check_extras(&req.transition_attributes, &[])?;
        let next = phase(&req.target)?;
        let batch = req
            .transition_attributes
            .get(BATCH)
            .map(pieces)
            .transpose()?;
        let op = Op::TransitionItem {
            key: key.into(),
            request: req.clone(),
        };
        self.shop
            .lock()
            .unwrap()
            .revise(key, req.expected_version.as_deref(), op, |job| {
                job.phase = next;
                if let Some(count) = batch {
                    job.pieces = Some(count);
                }
                if let Some(note) = &req.comment {
                    job.notes.push(note.clone());
                }
            })
    }

    fn list_comments(&self, key: &str, page: PageReq) -> DomainResult<Page<Comment>> {
        let shop = self.shop.lock().unwrap();
        let job = shop.job(key)?;
        let notes = (0..job.notes.len()).map(|i| job.note(i)).collect();
        Ok(Page::paginate_vec(
            notes,
            parse_offset_cursor(page.cursor.as_deref())?,
            page.limit,
        ))
    }

    fn add_comment(&self, key: &str, body: &str) -> DomainResult<Comment> {
        let mut shop = self.shop.lock().unwrap();
        let job = shop
            .jobs
            .get_mut(key)
            .ok_or_else(|| DomainError::ItemNotFound(key.into()))?;
        job.notes.push(body.into());
        let note = job.note(job.notes.len() - 1);
        shop.commits.push(Op::Comment {
            key: key.into(),
            body: body.into(),
        });
        Ok(note)
    }
}

impl GraphPort for Kiln {
    fn supports_custom_relations(&self) -> bool {
        false
    }

    fn list_link_types(&self) -> DomainResult<Vec<LinkTypeDef>> {
        Ok(vec![LinkTypeDef {
            id: "prerequisite".into(),
            name: "Prerequisite".into(),
            outward: Some("blocks".into()),
            inward: Some("blocked by".into()),
            directed: true,
        }])
    }

    fn list_relations(&self, key: &str) -> DomainResult<Vec<Relation>> {
        let shop = self.shop.lock().unwrap();
        shop.job(key)?;
        Ok(shop
            .prerequisites
            .iter()
            .enumerate()
            .filter_map(|(i, (before, after))| {
                let (kind, other) = if key == before {
                    (Blocks, after)
                } else if key == after {
                    (BlockedBy, before)
                } else {
                    return None;
                };
                Some(Relation {
                    id: i.to_string(),
                    kind,
                    direction: None,
                    target_key: other.clone(),
                    target_id: None,
                    target_title: Some(shop.jobs[other].caption.clone()),
                    native_type: Some("Prerequisite".into()),
                })
            })
            .collect())
    }

    fn add_relation(&self, from: &str, kind: &RelationKind, to: &str) -> DomainResult<()> {
        let (before, after) = match kind {
            Blocks => (from, to),
            BlockedBy => (to, from),
            _ => return Err(DomainError::Unsupported(kind.to_string())),
        };
        let mut shop = self.shop.lock().unwrap();
        shop.job(before)?;
        shop.job(after)?;
        shop.prerequisites.push((before.into(), after.into()));
        shop.commits.push(Op::Link {
            from: from.into(),
            kind: kind.clone(),
            to: to.into(),
        });
        Ok(())
    }

    fn remove_relation(&self, _: &str, _: &str) -> DomainResult<()> {
        Err(DomainError::Unsupported(
            "Prerequisites are permanent".into(),
        ))
    }
}

#[test]
fn both_prerequisite_spellings_round_trip_as_one_directed_edge() {
    let a = CONTRACT.key;
    let b = CONTRACT.target;
    for (from, kind, to) in [(a, Blocks, b), (b, BlockedBy, a)] {
        let kiln = Kiln::open();
        kiln.add_relation(from, &kind, to).unwrap();
        let outgoing = kiln.list_relations(a).unwrap();
        let incoming = kiln.list_relations(b).unwrap();
        assert_eq!(outgoing[0].kind, Blocks);
        assert_eq!(outgoing[0].target_key, b);
        assert_eq!(incoming[0].kind, BlockedBy);
        assert_eq!(incoming[0].target_key, a);
        assert_eq!(outgoing[0].id, incoming[0].id);
    }
}

#[test]
fn unmapped_fields_never_commit_a_partial_job() {
    use serde_json::{from_value, json};

    let kiln = Kiln::open();
    let key = CONTRACT.key;
    let original = kiln.get_item(key).unwrap();
    for (name, value) in [
        ("kind", json!("Bug")),
        ("priority", json!("High")),
        ("milestone", json!("Q3")),
        ("assignees", json!(["sam"])),
        ("labels", json!(["ready"])),
        ("parent_key", json!(CONTRACT.target)),
        ("attributes", json!({"Size":AttributeValue::int(3)})),
    ] {
        let create =
            from_value(json!({"project_key":CONTRACT.project, "title":"New", (name):value}))
                .unwrap();
        let patch = from_value(json!({"title":"Changed", (name):value})).unwrap();
        for result in [kiln.create_item(&create), kiln.patch_item(key, &patch)] {
            assert!(
                matches!(result, Err(DomainError::Unsupported(_))),
                "{name}: {result:?}"
            );
        }
    }
    assert_eq!(kiln.get_item(key).unwrap(), original);
    assert!(kiln.writes().is_empty());
}
