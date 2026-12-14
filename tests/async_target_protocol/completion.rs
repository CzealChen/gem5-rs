use super::*;

struct Reply(Option<TargetCompletion>);

impl MemoryTarget for Reply {
    fn try_send(
        &mut self,
        id: TargetRequestId,
        _: usize,
        _: &Request,
        ctx: &mut TargetContext,
    ) -> Result<TargetSend, String> {
        ctx.complete(id, self.0.take().unwrap());
        Ok(TargetSend::Accepted)
    }

    fn advance(&mut self, _: &mut TargetContext) -> Result<(), String> {
        Ok(())
    }

    fn pending_work(&self) -> usize {
        0
    }
}

#[test]
fn incompatible_completions_fail_before_delivery_or_exit() {
    use ResponseResult::{ReadData, WriteAck};
    use TargetCompletion::{Exit, Functional, Respond};

    for (action, reply) in [
        (read(0, 7, 64, 4), Respond(WriteAck)),
        (read(0, 7, 64, 4), Respond(ReadData([0; 3].into()))),
        (
            read(0, 7, 64, 4),
            Functional(Box::new(|_| ReadData([0; 5].into()))),
        ),
        (read(0, 7, 64, 4), Exit(0)),
        (write(0, 7, 64, &[1]), Respond(ReadData([0].into()))),
        (
            SourceAction::Send {
                at: 0,
                id: 7,
                address: PhysicalAddress(64),
                operation: Operation::Fetch { size: 4 },
            },
            Respond(WriteAck),
        ),
    ] {
        let mut source = ScriptSource {
            actions: vec![action],
            ..Default::default()
        };
        let mut system = System::new(vec![0]).unwrap();
        system
            .mount(MemoryMount::device(
                PhysicalAddress(64),
                16,
                Reply(Some(reply)),
            ))
            .unwrap();
        system.add_source(0, 0, &mut source).unwrap();
        let error = system.run(LIMITS).unwrap_err();
        assert!(
            error.contains("invalid target response") && error.contains("0x40"),
            "{error}"
        );
        assert!(source.received.is_empty());
    }
}
