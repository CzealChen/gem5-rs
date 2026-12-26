#[derive(Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Replacement {
    #[default]
    Lru,
    Fifo,
}

impl Replacement {
    pub(super) fn is_lru(&self) -> bool {
        matches!(self, Self::Lru)
    }

    pub(super) fn touch(self, rank: &mut u64, sequence: u64) {
        if self.is_lru() {
            *rank = sequence;
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Prefetcher {
    #[default]
    Disabled,
    NextLine,
    PreviousLine,
}

impl Prefetcher {
    pub(in crate::memory) fn candidate(self, address: u64, bytes: u64) -> Option<u64> {
        let base = address & !(bytes - 1);
        let next = match self {
            Self::Disabled => return None,
            Self::NextLine => base.checked_add(bytes)?,
            Self::PreviousLine => base.checked_sub(bytes)?,
        };
        (next >> 12 == base >> 12).then_some(next)
    }

    pub(super) fn decode<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Input {
            Legacy(bool),
            Named(Prefetcher),
        }
        Ok(
            match <Input as serde::Deserialize>::deserialize(deserializer)? {
                Input::Legacy(false) => Self::Disabled,
                Input::Legacy(true) => Self::NextLine,
                Input::Named(value) => value,
            },
        )
    }

    pub(super) fn encode<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Disabled | Self::NextLine => serializer.serialize_bool(*self == Self::NextLine),
            Self::PreviousLine => serde::Serialize::serialize(self, serializer),
        }
    }
}
