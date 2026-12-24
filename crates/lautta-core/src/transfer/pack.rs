// SPDX-License-Identifier: LGPL-2.1-or-later

use super::exec::{
    cleanup_temp, commit, keep_both, keeps_room, remove_if_exists, stat_dst, temp_path, ItemEnv, ItemJob,
    Outcome,
};
use super::model::Packing;
use crate::compress::{compress, CompressOptions};
use crate::error::{Error, ErrorKind, Result};
use crate::ops::PlanItem;
use crate::provider::{no_progress, Disposition, Lane, RenameMode, WriteOptions};
use crate::vpath::VPath;
use std::fs::File;

pub(super) async fn run(env: &ItemEnv, job: &ItemJob) -> Result<Outcome> {
    let plan = &job.plan;
    let packing = env
        .options
        .packing
        .as_ref()
        .ok_or_else(|| Error::new(ErrorKind::Internal, "nothing to compress"))?;
    if packing.lost_its_password() {
        return Err(Error::kind(ErrorKind::PasswordRequired));
    }
    let part = temp_path(&plan.dst, &job.temp_name)?;
    if !job.fresh {
        remove_if_exists(&*env.dst, &part).await?;
    }
    match stat_dst(env, &plan.dst.path).await {
        Ok(None) => {}
        Ok(Some(_)) | Err(None) => return keep_both(env, plan).await,
        Err(Some(e)) => return Err(e),
    }
    write(env, packing, job, &part).await?;
    commit(env, true)?;
    let placed = env.dst.rename(&part, &plan.dst.path, RenameMode::NoReplace).await;
    match placed {
        Err(e) if e.kind == ErrorKind::AlreadyExists => {
            cleanup_temp(&*env.dst, job).await;
            commit(env, false)?;
            keep_both(env, plan).await
        }
        placed => placed.map(|()| Outcome::Done),
    }
}

async fn write(env: &ItemEnv, packing: &Packing, job: &ItemJob, part: &VPath) -> Result<()> {
    let opts = options(env, packing, job);
    let wire = WriteOptions {
        disposition: Disposition::Create,
        lane: Lane::Stream,
        ..WriteOptions::default()
    };
    if let Some(fd) = env.dst.open_local_write(part, &wire).await? {
        let (file, sources) = (File::from(fd), &packing.sources);
        let packed = if keeps_room(env) {
            compress(&*env.resolver, sources, env.room.guard(file, 0)?, &opts).await
        } else {
            compress(&*env.resolver, sources, file, &opts).await
        };
        return packed.map(|_| ());
    }
    let (read_end, write_end) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?;
    let (packed, uploaded) = tokio::join!(
        compress(&*env.resolver, &packing.sources, File::from(write_end), &opts),
        env.dst.upload_from(read_end, part, wire, no_progress()),
    );
    uploaded.and(packed.map(|_| ()))
}

fn options(env: &ItemEnv, packing: &Packing, job: &ItemJob) -> CompressOptions {
    CompressOptions {
        total_hint: job.plan.size,
        spool_dir: Some(env.scratch_dir.clone()),
        room: env.room.clone(),
        progress: env.progress.clone(),
        password: packing.password.clone(),
        writing: being_written(&job.plan, &job.temp_name),
        ..CompressOptions::new(packing.kind)
    }
}

fn being_written(plan: &PlanItem, temp_name: &[u8]) -> Vec<Vec<u8>> {
    let name = plan.dst.name().unwrap_or_default();
    vec![name.to_vec(), temp_name.to_vec()]
}
