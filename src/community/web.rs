use super::*;

#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ReviewAction {
    Submit {
        start_ms: u32,
        end_ms: u32,
    },
    Vote {
        observation: String,
        value: VoteValue,
    },
    Report {
        observation: String,
        reason: Reason,
    },
}

pub(crate) struct Review {
    server: String,
    pending: Pending,
}

impl Review {
    pub(crate) fn prepare(
        server: &str,
        key: &str,
        path: &Path,
        action: ReviewAction,
    ) -> Result<Self, Error> {
        let original = Original::open(path)?;
        let action = match action {
            ReviewAction::Submit { start_ms, end_ms } => {
                let document = soundskip::mark_pcm_v1(&original.pcm()?, key, start_ms, end_ms)
                    .map_err(|_| Error::Audio)?;
                let mark = Mark {
                    source_digest: original.digest.clone(),
                    clock: Clock::Pcm8kSamples,
                    document,
                };
                let proposal = verify_mark(&original, &mark)?;
                if proposal.intervals.len() != 1
                    || proposal.intervals[0].start_ms != start_ms
                    || proposal.intervals[0].end_ms != end_ms
                {
                    return Err(Error::Audio);
                }
                let mut random = [0u8; 32];
                getrandom::fill(&mut random).map_err(|_| Error::File)?;
                Action::Submit {
                    idempotency_key: hash(&random),
                    mark,
                }
            }
            ReviewAction::Vote { observation, value } => Action::Vote { observation, value },
            ReviewAction::Report {
                observation,
                reason,
            } => Action::Report {
                observation,
                reason,
            },
        };
        let pending = Pending {
            version: 1,
            server: ServerUrl::new(server)
                .map_err(|_| Error::Document)?
                .as_str()
                .into(),
            public_key: key.into(),
            source_digest: original.digest,
            action,
        };
        pending.validate()?;
        Ok(Self {
            // Web trust checks use the exact setting; the SDK requires a canonical URL.
            server: server.into(),
            pending,
        })
    }

    pub(crate) fn review(&self) -> Result<serde_json::Value, Error> {
        Ok(serde_json::json!({
            "server": self.server,
            "body": self.pending.body(),
            "confirmation": self.pending.confirmation()?,
        }))
    }

    pub(crate) fn verify(
        &self,
        server: &str,
        key: &str,
        path: &Path,
        confirmation: &str,
    ) -> Result<(), Error> {
        self.pending.validate()?;
        if server != self.server
            || key != self.pending.public_key
            || confirmation != self.pending.confirmation()?
        {
            return Err(Error::Confirmation);
        }
        let original = Original::open(path)?;
        if original.digest != self.pending.source_digest {
            return Err(Error::Digest);
        }
        if let Action::Submit { mark, .. } = &self.pending.action {
            verify_mark(&original, mark)?;
        }
        Ok(())
    }

    pub(crate) fn credential(&self, token: &str) -> Result<Credential, Error> {
        if token.len() > 251 {
            return Err(Error::Credential);
        }
        Credential::new(
            ServerUrl::new(&self.pending.server).map_err(|_| Error::Credential)?,
            token.trim_end_matches('\n').trim_end_matches('\r'),
        )
        .map_err(|_| Error::Credential)
    }

    pub(crate) fn send<T: Transport>(
        &self,
        credential: &Credential,
        transport: T,
    ) -> Result<serde_json::Value, Error> {
        send_with(&self.pending, credential, transport)
    }
}

pub(crate) fn lookup<T: Transport>(
    server: &str,
    key: &str,
    path: &Path,
    transport: T,
) -> Result<Option<Proposal>, Error> {
    super::lookup_with(server, key, path, transport)
}
