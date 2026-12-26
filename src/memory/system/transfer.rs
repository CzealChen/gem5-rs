use super::*;

impl System<'_> {
    pub(super) fn retry_edge(&self, tx: usize) -> Result<Tick, String> {
        let now = self.queue.now();
        if self.transfers.contains_key(&tx) {
            return Ok(now);
        }
        let port = self.transactions[&tx].record.request.source;
        match self.ports.clock(port) {
            Some(clock) => clock
                .edge_at_or_after(now)
                .ok_or_else(|| "retry edge tick overflow".into()),
            None => Ok(now),
        }
    }

    pub(super) fn hop_phase(&self, hop: usize) -> usize {
        usize::from(ARBITRATE) + 2 * self.network.hops[hop].depth
    }

    pub(super) fn schedule_hop(&mut self, hop: usize) -> Result<(), String> {
        if !self.arbiters[hop].scheduled {
            self.arbiters[hop].scheduled = true;
            self.queue.schedule_phase(
                self.queue.now(),
                self.hop_phase(hop),
                Event::HopGrant(hop),
            )?;
        }
        Ok(())
    }

    pub(super) fn offer(&mut self, input: fabric::Ingress, tx: usize) -> Result<(), String> {
        if self.arbiters[input.hop].offer(input.rank, tx, self.queue.now())? {
            self.schedule_hop(input.hop)?;
        }
        Ok(())
    }

    pub(super) fn grant_hop(&mut self, hop: usize) -> Result<(), String> {
        let at = self.queue.now().0;
        for fabric::Decision {
            tx,
            rank,
            offered_at,
            retry,
            accepted,
        } in self.arbiters[hop].arbitrate(&self.suspended)
        {
            if !accepted {
                self.record_admission(tx, TargetSend::Rejected, retry);
                continue;
            }
            self.record_admission(tx, TargetSend::Accepted, retry);
            let record = &self.transactions[&tx].record;
            let stats = &mut self.arbiters[hop].stats;
            stats.capacity_wait_ticks = stats
                .capacity_wait_ticks
                .checked_add(at - offered_at.0)
                .ok_or("interconnect capacity wait counter overflow")?;
            stats.accepted += 1;
            stats.request_bytes += record.request.operation.payload_bytes();
            let transfer = self.transfers.entry(tx).or_default();
            transfer.path.push(fabric::ReturnPath {
                hop,
                entered_at: at,
                input_rank: rank,
            });
            let stage = &self.network.hops[hop];
            let mut start = at;
            if let Some(rate) = stage.bandwidth {
                let output = stage
                    .links
                    .iter()
                    .position(|link| link.range.contains(&record.request.address.0))
                    .unwrap_or(stage.links.len());
                let bytes = record.request.operation.payload_bytes();
                (start, transfer.payload_ticks) = self.transfer_layers[hop].reserve_request(
                    output,
                    rate,
                    at,
                    bytes,
                    transfer.payload_ticks,
                )?;
                stats.request_wait_ticks = stats
                    .request_wait_ticks
                    .checked_add(start - at)
                    .ok_or("request layer wait counter overflow")?;
            }
            let send_at = start
                .checked_add(stage.forward)
                .ok_or("interconnect forwarding tick overflow")?;
            self.queue.schedule_phase(
                Tick(send_at),
                usize::from(ARBITRATE) + 2 * stage.depth + 1,
                Event::Forward { hop, tx },
            )?;
        }
        Ok(())
    }

    pub(super) fn forward(&mut self, hop: usize, tx: usize) -> Result<(), String> {
        let req = &self.transactions[&tx].record.request;
        let next =
            super::access::AccessSpan::new(req.address, req.operation.size()).and_then(|span| {
                let link = self.network.hops[hop]
                    .links
                    .iter()
                    .find(|l| l.range.contains(&req.address.0))
                    .ok_or(Fault::Unmapped)?;
                span.within(&link.range)?;
                Ok(link.receiver)
            });
        let stats = &mut self.arbiters[hop].stats;
        stats.forward_ticks = stats
            .forward_ticks
            .checked_add(self.network.hops[hop].forward)
            .ok_or("interconnect forward tick counter overflow")?;
        self.arbiters[hop].stats.forwarded += u64::from(next.is_ok());
        match next {
            Ok(receiver) => self.dispatch(receiver, tx),
            Err(fault) => self.accept_fault(tx, fault, false),
        }
    }

    pub(super) fn release_hop(&mut self, hop: usize) -> Result<(), String> {
        for (rank, tx) in self.arbiters[hop].release() {
            self.queue.schedule(
                self.retry_edge(tx)?,
                ARBITRATE,
                Event::ResumeHop(fabric::Ingress { hop, rank }, tx),
            )?;
        }
        Ok(())
    }

    pub(super) fn return_response(&mut self, tx: usize, exit: Option<u64>) -> Result<(), String> {
        let transfer = self
            .transfers
            .get_mut(&tx)
            .ok_or("missing buffered response path")?;
        let path = &mut transfer.path;
        let Some(&fabric::ReturnPath {
            hop,
            entered_at: entered,
            input_rank: rank,
        }) = path.last()
        else {
            return self.schedule_delivery(self.queue.now().0, tx, exit);
        };
        let stage = &self.network.hops[hop];
        let now = self.queue.now().0;
        let mut schedule = |start: u64| {
            let at = start
                .checked_add(stage.response)
                .ok_or("response header overflow")?;
            self.queue.schedule(
                Tick(at),
                RESPOND,
                Event::Return {
                    hop,
                    tx,
                    entered,
                    exit,
                },
            )
        };
        if let Some(rate) = stage.bandwidth {
            let bytes = self.transactions[&tx].record.response_bytes();
            let stats = &mut self.arbiters[hop].stats;
            let (_, payload) = self.transfer_layers[hop].reserve_response(
                rank,
                rate,
                now,
                bytes,
                transfer.payload_ticks,
                |start| {
                    let wait = stats
                        .response_wait_ticks
                        .checked_add(start - now)
                        .ok_or("response layer wait counter overflow")?;
                    schedule(start)?;
                    stats.response_wait_ticks = wait;
                    Ok(())
                },
            )?;
            transfer.payload_ticks = payload;
        } else {
            schedule(now)?;
        }
        let port = self.transactions[&tx].record.request.source;
        self.traffic.get_mut(&port).unwrap().response(path.len());
        path.pop();
        Ok(())
    }
}
