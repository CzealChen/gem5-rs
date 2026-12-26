use super::*;

impl System<'_> {
    pub(super) fn offer_response(&mut self, tx: usize, exit: Option<u64>) -> Result<(), String> {
        let port = self.transactions[&tx].record.request.source;
        if let Some(queue) = self.responses.get_mut(&port) {
            queue.offer(tx, exit)?;
            return Ok(());
        }
        self.try_delivery(port, tx, exit, false)
    }

    pub(super) fn resume_response(&mut self, port: SourceId, tx: usize) -> Result<(), String> {
        let sender = self
            .responses
            .get_mut(&port)
            .ok_or("response retry without sender")?;
        if !sender.resume(tx) {
            return Err("response retry lost its head".into());
        }
        let (tx, exit, retry) = sender.candidate().expect("resumed response");
        self.try_delivery(port, tx, exit, retry)
    }

    fn try_delivery(
        &mut self,
        port: SourceId,
        tx: usize,
        exit: Option<u64>,
        retry: bool,
    ) -> Result<(), String> {
        let owner = self.ports.owner(port);
        let record = &self.transactions[&tx].record;
        let now = self.queue.now();
        let admission = self
            .sources
            .get_mut(&owner)
            .unwrap()
            .as_source_mut()
            .try_response(
                now,
                ResponseOffer {
                    request: &record.request,
                    result: record.result.as_ref().expect("completed response"),
                    retry,
                },
            );
        if retry || admission != ResponseAdmission::Accepted {
            let counts = &mut self.traffic.get_mut(&port).unwrap().port;
            counts.response_retries += u64::from(retry);
            counts.response_rejected += u64::from(admission != ResponseAdmission::Accepted);
        }
        match admission {
            ResponseAdmission::Accepted => {
                self.respond(owner, tx, exit)?;
                if let Some(sender) = self.responses.get_mut(&port) {
                    sender.decide(true);
                    if let Some(next) = sender.schedule() {
                        self.queue.schedule(
                            now,
                            RESPOND,
                            Event::ResumeResponse { port, tx: next },
                        )?;
                    } else {
                        self.responses.remove(&port);
                    }
                }
            }
            ResponseAdmission::RetryAt(at) => {
                if at <= now {
                    return Err("response retry must be in the future".into());
                }
                let edge = match self.ports.clock(port) {
                    Some(clock) => clock
                        .edge_at_or_after(at)
                        .ok_or("response retry edge overflow")?,
                    None => at,
                };
                let sender = match self.responses.entry(port) {
                    std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        let sender =
                            entry.insert(fabric::Sender::new(self.ports.window(port).get()));
                        sender.offer(tx, exit)?;
                        sender
                    }
                };
                sender.decide(false);
                let tx = sender.schedule().expect("rejected response");
                self.queue
                    .schedule(edge, RESPOND, Event::ResumeResponse { port, tx })?;
            }
        }
        Ok(())
    }

    fn respond(&mut self, owner: SourceId, tx: usize, exit: Option<u64>) -> Result<(), String> {
        self.record_delivery(tx);
        let tracked = self.transactions.get_mut(&tx).unwrap();
        let receiver = tracked.cache_receiver.take();
        let record = &mut tracked.record;
        record.delivery_order = Some(self.deliveries);
        self.deliveries += 1;
        let response = Response {
            source: record.request.source,
            id: record.request.id,
            result: if self.trace {
                record.result.clone()
            } else {
                record.result.take()
            }
            .expect("completed transaction has a response"),
        };
        self.finish_live(response.source, response.id);
        if !self.trace {
            self.transactions.remove(&tx);
        }
        if let Some(code) = exit
            && self.stopping.is_none()
            && !self
                .sources
                .get_mut(&owner)
                .unwrap()
                .as_cpu_mut()
                .is_some_and(|cpu| cpu.defer_exit(code))
        {
            self.sources
                .get_mut(&owner)
                .unwrap()
                .as_source_mut()
                .on_event(self.queue.now().0, SourceEvent::Response(response));
            self.stopping = Some(StopReason::Exit(code));
        } else {
            self.notify(owner, SourceEvent::Response(response))?;
        }
        if let Some(receiver) = receiver {
            self.release_cache(receiver)?;
        }
        Ok(())
    }
}
