//! core の求める保存の口
//!
//! 読むのも書くのもメモリだけで、待つことがない（1 つの操作の変更が、1 つの要求にまとまる）。待つのは、サーバに
//! 直接聞くもの（[`sync`]）だけ。

mod absent;
mod bookmarks;
mod entities;
mod relations;
mod sync;
mod trash;
mod users;
mod writes;

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use flequit_core::InfrastructureRepositoriesTrait;
use flequit_core::ports::infrastructure_repositories::{
    FailedSyncChange, SyncDiagnosticsPort, SyncQueueSummary, SyncRepairReport, SyncRequeueReport,
};
use flequit_model::models::task_projects::project::Project;
use flequit_model::models::task_projects::recurrence_rule::RecurrenceRule;
use flequit_model::models::task_projects::tag::Tag;
use flequit_model::models::task_projects::task::Task;
use flequit_model::models::task_projects::task_assignment::TaskAssignment;
use flequit_model::models::task_projects::task_list::TaskList;
use flequit_model::models::task_projects::task_recurrence::TaskRecurrence;
use flequit_model::models::task_projects::task_tag::TaskTag;
use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_repository::repositories::patchable_trait::Patchable;
use flequit_types::errors::repository_error::RepositoryError;
use flequit_web_api::ProjectEdit;
use tokio::sync::watch;

use self::bookmarks::Bookmarks;
use self::entities::Entities;
use self::relations::Relations;
use self::users::{Accounts, Users};
use crate::link::Line;
use crate::memory::ProjectData;
use crate::state::{Shared, Status, invalid};

type Result<T> = std::result::Result<T, RepositoryError>;

/// メモリの上のリポジトリ
#[derive(Debug)]
pub struct WebRepositories {
    shared: Arc<Shared>,
    line: Line,
    accounts: Accounts,
    users: Users,
    projects: Projects,
    task_lists: Entities<TaskList>,
    tags: Entities<Tag>,
    tasks: Entities<Task>,
    rules: Entities<RecurrenceRule>,
    task_tags: Relations<TaskTag>,
    assignments: Relations<TaskAssignment>,
    recurrences: Relations<TaskRecurrence>,
    bookmarks: Bookmarks,
}

impl WebRepositories {
    pub(crate) fn new(shared: Arc<Shared>, line: Line) -> Self {
        Self {
            accounts: Accounts(shared.clone()),
            users: Users(shared.clone()),
            projects: Projects(shared.clone()),
            task_lists: Entities::new(shared.clone()),
            tags: Entities::new(shared.clone()),
            tasks: Entities::new(shared.clone()),
            rules: Entities::new(shared.clone()),
            task_tags: Relations::new(shared.clone()),
            assignments: Relations::new(shared.clone()),
            recurrences: Relations::new(shared.clone()),
            bookmarks: Bookmarks(shared.clone()),
            shared,
            line,
        }
    }

    /// サーバとのつながりの様子。変わるたびに届く
    pub fn status(&self) -> watch::Receiver<Status> {
        self.shared.status()
    }
}

#[async_trait]
impl InfrastructureRepositoriesTrait for WebRepositories {
    type AccountsRepository = Accounts;
    type ProjectsRepository = Projects;
    type TagsRepository = Entities<Tag>;
    type TasksRepository = Entities<Task>;
    type TaskListsRepository = Entities<TaskList>;
    type UsersRepository = Users;
    type RecurrenceRulesRepository = Entities<RecurrenceRule>;
    type TaskAssignmentsRepository = Relations<TaskAssignment>;
    type TaskTagsRepository = Relations<TaskTag>;
    type TaskRecurrencesRepository = Relations<TaskRecurrence>;
    type TagBookmarksRepository = Bookmarks;

    fn accounts(&self) -> &Accounts {
        &self.accounts
    }

    fn projects(&self) -> &Projects {
        &self.projects
    }

    fn tags(&self) -> &Entities<Tag> {
        &self.tags
    }

    fn tasks(&self) -> &Entities<Task> {
        &self.tasks
    }

    fn task_lists(&self) -> &Entities<TaskList> {
        &self.task_lists
    }

    fn users(&self) -> &Users {
        &self.users
    }

    fn recurrence_rules(&self) -> &Entities<RecurrenceRule> {
        &self.rules
    }

    fn task_assignments(&self) -> &Relations<TaskAssignment> {
        &self.assignments
    }

    fn task_tags(&self) -> &Relations<TaskTag> {
        &self.task_tags
    }

    fn task_recurrences(&self) -> &Relations<TaskRecurrence> {
        &self.recurrences
    }

    fn tag_bookmarks(&self) -> &Bookmarks {
        &self.bookmarks
    }

    // dyn justified: the trait fixes the error type.
    async fn initialize(&mut self) -> std::result::Result<(), Box<dyn std::error::Error>> {
        Ok(())
    }

    // dyn justified: the trait fixes the error type.
    async fn cleanup(&mut self) -> std::result::Result<(), Box<dyn std::error::Error>> {
        Ok(())
    }
}

/// Automerge への反映待ちは、ブラウザには無い
#[async_trait]
impl SyncDiagnosticsPort for WebRepositories {
    async fn sync_queue_summary(&self) -> Result<Option<SyncQueueSummary>> {
        Ok(None)
    }

    async fn failed_sync_changes(&self, _limit: u64) -> Result<Vec<FailedSyncChange>> {
        Ok(Vec::new())
    }

    async fn requeue_failed_sync_changes(&self, _ids: &[i64]) -> Result<SyncRequeueReport> {
        Ok(SyncRequeueReport::default())
    }

    async fn repair_failed_sync_changes(&self) -> Result<SyncRepairReport> {
        Ok(SyncRepairReport::default())
    }
}

#[derive(Debug)]
pub struct Projects(Arc<Shared>);

impl Patchable<Project, ProjectId> for Projects {}

#[async_trait]
impl Repository<Project, ProjectId> for Projects {
    async fn save(
        &self,
        project: &Project,
        _user_id: &UserId,
        _timestamp: &DateTime<Utc>,
    ) -> Result<()> {
        self.0.write(|state| {
            let me = state.identity.user_id;
            let Some(before) = state.projects.get(&project.id) else {
                if project.owner_id.is_some_and(|owner| owner != me) {
                    return Err(invalid("a new project belongs to whoever makes it"));
                }
                return state.create_project(ProjectData::new(Project {
                    owner_id: Some(me),
                    ..project.clone()
                }));
            };
            if before.project.owner_id != project.owner_id {
                return Err(invalid("the owner cannot be changed in a browser"));
            }
            let put = ProjectEdit::PutProject(Box::new(project.clone()));
            state.write_project(project.id, vec![put])
        })
    }

    async fn find_by_id(&self, id: &ProjectId) -> Result<Option<Project>> {
        let found = |data: &ProjectData| data.project.clone();
        Ok(self.0.with(|state| state.project(id).map(found)))
    }

    async fn find_all(&self) -> Result<Vec<Project>> {
        let mut projects: Vec<Project> = self.0.with(|state| {
            let all = state.projects.values().map(|data| &data.project);
            all.filter(|project| !project.deleted).cloned().collect()
        });
        projects.sort_by_key(|project| project.order_index);
        Ok(projects)
    }

    /// 削除はゴミ箱へ移すことだけ（[`trash`]）
    async fn delete(&self, _id: &ProjectId) -> Result<()> {
        Err(invalid("a project goes to the trash with its contents"))
    }

    async fn exists(&self, id: &ProjectId) -> Result<bool> {
        Ok(self.0.with(|state| state.project(id).is_some()))
    }

    async fn count(&self) -> Result<u64> {
        Ok(self.find_all().await?.len() as u64)
    }
}
