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

pub(crate) struct Review(Pending);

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
            server: server.into(),
            public_key: key.into(),
            source_digest: original.digest,
            action,
        };
        pending.validate()?;
        Ok(Self(pending))
    }

    pub(crate) fn review(&self) -> Result<serde_json::Value, Error> {
        Ok(serde_json::json!({
            "server": self.0.server,
            "body": self.0.body(),
            "confirmation": self.0.confirmation()?,
        }))
    }

    pub(crate) fn verify(
        &self,
        server: &str,
        key: &str,
        path: &Path,
        confirmation: &str,
    ) -> Result<(), Error> {
        self.0.validate()?;
        if server != self.0.server
            || key != self.0.public_key
            || confirmation != self.0.confirmation()?
        {
            return Err(Error::Confirmation);
        }
        let original = Original::open(path)?;
        if original.digest != self.0.source_digest {
            return Err(Error::Digest);
        }
        if let Action::Submit { mark, .. } = &self.0.action {
            verify_mark(&original, mark)?;
        }
        Ok(())
    }

    pub(crate) fn credential(&self, token: &str) -> Result<Credential, Error> {
        if token.len() > 251 {
            return Err(Error::Credential);
        }
        Credential::new(
            ServerUrl::new(&self.0.server).map_err(|_| Error::Credential)?,
            token.trim_end_matches('\n').trim_end_matches('\r'),
        )
        .map_err(|_| Error::Credential)
    }

    pub(crate) fn send<T: Transport>(
        &self,
        credential: &Credential,
        transport: T,
    ) -> Result<serde_json::Value, Error> {
        send_with(&self.0, credential, transport)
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
