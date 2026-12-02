use vstd::prelude::*;

verus! {

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Need {
    pub memory_mib: u64,
    pub macos: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Usage {
    pub running: usize,
    pub macos: usize,
    pub memory_mib: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Limits {
    pub max_running: usize,
    pub macos_max: usize,
    pub budget_mib: Option<u64>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Short {
    pub count: bool,
    pub memory: bool,
    pub macos: bool,
}

pub(crate) open spec fn within(limits: Limits, usage: Usage) -> bool {
    &&& usage.running <= limits.max_running
    &&& usage.macos <= limits.macos_max
    &&& limits.budget_mib matches Some(budget) ==> usage.memory_mib <= budget
}

pub(crate) open spec fn short_spec(limits: Limits, usage: Usage, need: Need) -> Short {
    Short {
        count: usage.running >= limits.max_running,
        memory: limits.budget_mib matches Some(budget) && usage.memory_mib + need.memory_mib > budget,
        macos: need.macos && usage.macos >= limits.macos_max,
    }
}

pub(crate) open spec fn any_spec(short: Short) -> bool {
    short.count || short.memory || short.macos
}

pub(crate) open spec fn hits_spec(short: Short, need: Need) -> bool {
    short.count || short.memory || (short.macos && need.macos)
}

pub(crate) open spec fn taken(usage: Usage, need: Need) -> Usage {
    Usage {
        running: (usage.running + 1) as usize,
        macos: if need.macos { (usage.macos + 1) as usize } else { usage.macos },
        memory_mib: (usage.memory_mib + need.memory_mib) as u64,
    }
}

impl Short {
    pub(crate) fn any(self) -> (r: bool)
        ensures
            r == any_spec(self),
    {
        self.count || self.memory || self.macos
    }

    pub(crate) fn hits(self, need: Need) -> (r: bool)
        ensures
            r == hits_spec(self, need),
    {
        self.count || self.memory || (self.macos && need.macos)
    }

    pub(crate) fn add(&mut self, other: Short)
        ensures
            final(self).count == (old(self).count || other.count),
            final(self).memory == (old(self).memory || other.memory),
            final(self).macos == (old(self).macos || other.macos),
    {
        self.count = self.count || other.count;
        self.memory = self.memory || other.memory;
        self.macos = self.macos || other.macos;
    }
}

pub(crate) fn short(limits: Limits, usage: Usage, need: Need) -> (r: Short)
    ensures
        r == short_spec(limits, usage, need),
{
    Short {
        count: usage.running >= limits.max_running,
        memory: match limits.budget_mib {
            Some(budget) => usage.memory_mib > budget || need.memory_mib > budget - usage.memory_mib,
            None => false,
        },
        macos: need.macos && usage.macos >= limits.macos_max,
    }
}

pub(crate) fn admit(limits: Limits, usage: Usage, blocked: Short, need: Need) -> (r: Option<Usage>)
    ensures
        r is Some <==> !hits_spec(blocked, need) && !any_spec(short_spec(limits, usage, need))
            && usage.memory_mib + need.memory_mib <= u64::MAX,
        r matches Some(after) ==> after == taken(usage, need)
            && after.running <= limits.max_running
            && (need.macos ==> after.macos <= limits.macos_max)
            && (limits.budget_mib matches Some(budget) ==> after.memory_mib <= budget)
            && (within(limits, usage) ==> within(limits, after)),
{
    if blocked.hits(need) || short(limits, usage, need).any() {
        return None;
    }
    let memory_mib = usage.memory_mib.checked_add(need.memory_mib)?;
    Some(Usage {
        running: usage.running + 1,
        macos: if need.macos { usage.macos + 1 } else { usage.macos },
        memory_mib,
    })
}

}
