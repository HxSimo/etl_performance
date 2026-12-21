//! A release receipt is a cache for discovery under the scope lock. It never
//! authorizes mutation. Recovery always checks the target's full chain.
use super::*;

pub(super) const NAME: &str = "release.json";

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Stamp {
    pub len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Stamp {
    pub fn from(m: &fs::Metadata) -> Self {
        Self {
            len: m.len(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        }
    }
}

impl State {
    pub(super) fn confirm_release(&self) -> Result<()> {
        let released = |r| self.released.contains(&r);
        if self.phase != Phase::Released
            || self.conflict.is_some()
            || !self.failures.is_empty()
            || self.work.is_some()
            || !self.entries.is_empty()
            || !released(Resource::Child)
            || !released(Resource::Directory)
            || ((self.native.as_ref().is_some_and(|n| n.launched) || self.compose.is_some())
                && !released(Resource::Cluster))
            || (self.compose.is_some()
                && ![Resource::Container, Resource::Network, Resource::Volume]
                    .into_iter()
                    .all(released))
        {
            return Err(Fault::UnverifiedHistory);
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    version: V1,
    journal_version: V1,
    uid: u32,
    scope: FileId,
    index: FileId,
    root: FileId,
    marker: FileId,
    journal: FileId,
    stamp: Stamp,
    tip: Digest256,
    run: String,
    pub plan: Digest256,
    pub binding: Option<scope::Binding>,
}

impl Receipt {
    pub fn new(state: &State, chain: &Digest256, stamp: Stamp, scope: &Scope) -> Result<Self> {
        state.confirm_release()?;
        Ok(Self {
            version: V1,
            journal_version: state.version,
            uid: state.uid,
            scope: state.scope,
            index: scope.marker,
            root: state.root,
            marker: state.marker,
            journal: state.journal,
            stamp,
            tip: chain.clone(),
            run: state.run.clone(),
            plan: state.plan.clone(),
            binding: state.binding.clone(),
        })
    }

    // Bind the exact canonical encoding to the private owner marker and
    // receipt inode. The marker itself never appears in release.json.
    fn encoded(&self, token: &[u8], file: FileId) -> Result<Vec<u8>> {
        let mut bytes = b"etl-pg-released-v1\0".to_vec();
        bytes.extend_from_slice(token);
        serde_json::to_writer(&mut bytes, &(file, self)).map_err(|_| Fault::Io)?;
        serde_json::to_vec(&(Digest256::of(&bytes), self)).map_err(|_| Fault::Io)
    }

    fn validate(&self, root: &Path) -> Result<()> {
        let path = root.join(LOG);
        if !root.ends_with(&self.run)
            || !valid_id(&self.run)
            || self.uid != uid()
            || FileId::private(root, true)? != self.root
            || FileId::private(&path, false)? != self.journal
            || self.stamp != Stamp::from(&path.symlink_metadata()?)
            || self.stamp.len == 0
            || self.stamp.len > MAX_LOG
            || FileId::private(&root.join(MARKER), false)? != self.marker
            || !absent(&root.join("work"))?
        {
            return Err(Fault::InterruptedJournal);
        }
        Ok(())
    }

    pub fn load(root: &Path, scope: &Scope) -> Result<Self> {
        let path = root.join(NAME);
        let id = FileId::private(&path, false)?;
        let bytes = small_file(&path, id)?;
        #[cfg(test)]
        tests::count(|c| c.proofs += 1);
        let (_, proof): (Digest256, Self) =
            serde_json::from_slice(&bytes).map_err(|_| Fault::InterruptedJournal)?;
        if proof.scope != scope.id() || proof.index != scope.marker {
            return Err(Fault::AmbiguousScope);
        }
        proof.validate(root)?;
        let token = small_file(&root.join(MARKER), proof.marker)?;
        if token.len() != 64 || proof.encoded(&token, id)? != bytes {
            return Err(Fault::InterruptedJournal);
        }
        Ok(proof)
    }

    pub fn publish(&self, root: &Path, token: &str, budget: Budget<'_>) -> Result<()> {
        budget.check()?;
        self.validate(root)?;
        let path = root.join(NAME);
        if absent(&path)? {
            #[cfg(test)]
            tests::interrupt("before-stage");
            let mut stage = tempfile::NamedTempFile::new_in(root)?;
            let id = FileId::from(&stage.as_file().metadata()?);
            let bytes = self.encoded(token.as_bytes(), id)?;
            if bytes.len() > 4096 {
                return Err(Fault::JournalFull);
            }
            stage.write_all(&bytes)?;
            stage.as_file().sync_all()?;
            #[cfg(test)]
            tests::interrupt("after-stage");
            budget.check()?;
            self.validate(root)?;
            stage.persist_noclobber(&path).map_err(|_| Fault::Io)?;
            #[cfg(test)]
            tests::interrupt("after-publish");
        }
        // Also sync on retry after a crash between rename and directory sync.
        let id = FileId::private(&path, false)?;
        if small_file(&path, id)? != self.encoded(token.as_bytes(), id)? {
            return Err(Fault::InterruptedJournal);
        }
        budget.check()?;
        File::open(root)?.sync_all()?;
        #[cfg(test)]
        tests::interrupt("after-sync");
        budget.check()
    }
}
