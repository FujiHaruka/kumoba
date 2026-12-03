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

pub(crate) open spec fn nothing() -> Short {
    Short { count: false, memory: false, macos: false }
}

pub(crate) open spec fn union(a: Short, b: Short) -> Short {
    Short { count: a.count || b.count, memory: a.memory || b.memory, macos: a.macos || b.macos }
}

pub(crate) open spec fn stays_within(limits: Limits, after: Usage, need: Need) -> bool {
    &&& after.running <= limits.max_running
    &&& need.macos ==> after.macos <= limits.macos_max
    &&& limits.budget_mib matches Some(budget) ==> after.memory_mib <= budget
}

pub(crate) open spec fn ahead(usage: Usage, needs: Seq<Need>, granted: Seq<bool>, n: nat) -> Usage
    decreases n,
{
    if n == 0 {
        usage
    } else {
        let prior = ahead(usage, needs, granted, (n - 1) as nat);
        if granted[n - 1] {
            taken(prior, needs[n - 1])
        } else {
            prior
        }
    }
}

pub(crate) open spec fn admitted_at(limits: Limits, usage: Usage, needs: Seq<Need>, granted: Seq<bool>, i: int) -> bool {
    let before = ahead(usage, needs, granted, i as nat);
    &&& forall|j: int| 0 <= j < i && !#[trigger] granted[j]
        ==> !hits_spec(short_spec(limits, ahead(usage, needs, granted, j as nat), needs[j]), needs[i])
    &&& !any_spec(short_spec(limits, before, needs[i]))
    &&& before.memory_mib + needs[i].memory_mib <= u64::MAX
}

pub(crate) open spec fn granted_in_order(limits: Limits, usage: Usage, needs: Seq<Need>, granted: Seq<bool>) -> bool {
    &&& granted.len() == needs.len()
    &&& forall|i: int| 0 <= i < needs.len() ==> (#[trigger] granted[i] <==> admitted_at(limits, usage, needs, granted, i))
}

spec fn passed_over(limits: Limits, usage: Usage, needs: Seq<Need>, granted: Seq<bool>, n: nat) -> Short
    decreases n,
{
    if n == 0 {
        nothing()
    } else {
        let prior = passed_over(limits, usage, needs, granted, (n - 1) as nat);
        if granted[n - 1] {
            prior
        } else {
            union(prior, short_spec(limits, ahead(usage, needs, granted, (n - 1) as nat), needs[n - 1]))
        }
    }
}

spec fn waiting(limits: Limits, usage: Usage, queue: Seq<Need>, n: nat) -> Short
    decreases n,
{
    if n == 0 {
        nothing()
    } else {
        union(waiting(limits, usage, queue, (n - 1) as nat), short_spec(limits, usage, queue[n - 1]))
    }
}

proof fn passed_over_hits(limits: Limits, usage: Usage, needs: Seq<Need>, granted: Seq<bool>, n: nat, need: Need)
    requires
        n <= needs.len(),
        n <= granted.len(),
    ensures
        hits_spec(passed_over(limits, usage, needs, granted, n), need) <==> exists|j: int| 0 <= j < n && !#[trigger] granted[j]
            && hits_spec(short_spec(limits, ahead(usage, needs, granted, j as nat), needs[j]), need),
    decreases n,
{
    if n > 0 {
        passed_over_hits(limits, usage, needs, granted, (n - 1) as nat, need);
    }
}

proof fn waiting_hits(limits: Limits, usage: Usage, queue: Seq<Need>, n: nat, need: Need)
    requires
        n <= queue.len(),
    ensures
        hits_spec(waiting(limits, usage, queue, n), need) <==> exists|j: int| 0 <= j < n
            && hits_spec(#[trigger] short_spec(limits, usage, queue[j]), need),
    decreases n,
{
    if n > 0 {
        waiting_hits(limits, usage, queue, (n - 1) as nat, need);
    }
}

proof fn the_past_stays_put(limits: Limits, usage: Usage, needs: Seq<Need>, granted: Seq<bool>, more: bool, n: nat)
    requires
        n <= granted.len(),
    ensures
        ahead(usage, needs, granted.push(more), n) == ahead(usage, needs, granted, n),
        passed_over(limits, usage, needs, granted.push(more), n) == passed_over(limits, usage, needs, granted, n),
    decreases n,
{
    if n > 0 {
        the_past_stays_put(limits, usage, needs, granted, more, (n - 1) as nat);
        assert(granted.push(more)[n - 1] == granted[n - 1]);
    }
}

proof fn admitted_the_same(limits: Limits, usage: Usage, needs: Seq<Need>, granted: Seq<bool>, more: bool, i: int)
    requires
        0 <= i <= granted.len() < needs.len(),
    ensures
        admitted_at(limits, usage, needs, granted.push(more), i) == admitted_at(limits, usage, needs, granted, i),
{
    let next = granted.push(more);
    the_past_stays_put(limits, usage, needs, granted, more, i as nat);
    if admitted_at(limits, usage, needs, next, i) {
        assert forall|j: int| 0 <= j < i && !#[trigger] granted[j]
            implies !hits_spec(short_spec(limits, ahead(usage, needs, granted, j as nat), needs[j]), needs[i]) by {
            assert(next[j] == granted[j]);
            the_past_stays_put(limits, usage, needs, granted, more, j as nat);
        }
    }
    if admitted_at(limits, usage, needs, granted, i) {
        assert forall|j: int| 0 <= j < i && !#[trigger] next[j]
            implies !hits_spec(short_spec(limits, ahead(usage, needs, next, j as nat), needs[j]), needs[i]) by {
            assert(next[j] == granted[j]);
            the_past_stays_put(limits, usage, needs, granted, more, j as nat);
        }
    }
}

proof fn a_decision_keeps_the_order(limits: Limits, usage: Usage, needs: Seq<Need>, granted: Seq<bool>, more: bool)
    requires
        granted.len() < needs.len(),
        forall|i: int| 0 <= i < granted.len() ==> (#[trigger] granted[i] <==> admitted_at(limits, usage, needs, granted, i)),
        forall|i: int| 0 <= i < granted.len() && #[trigger] granted[i]
            ==> stays_within(limits, ahead(usage, needs, granted, (i + 1) as nat), needs[i]),
        more == admitted_at(limits, usage, needs, granted, granted.len() as int),
        more ==> stays_within(limits, taken(ahead(usage, needs, granted, granted.len()), needs[granted.len() as int]), needs[granted.len() as int]),
    ensures
        forall|i: int| 0 <= i <= granted.len() ==> (#[trigger] granted.push(more)[i] <==> admitted_at(limits, usage, needs, granted.push(more), i)),
        forall|i: int| 0 <= i <= granted.len() && #[trigger] granted.push(more)[i]
            ==> stays_within(limits, ahead(usage, needs, granted.push(more), (i + 1) as nat), needs[i]),
{
    let next = granted.push(more);
    assert forall|i: int| 0 <= i <= granted.len() implies (#[trigger] next[i] <==> admitted_at(limits, usage, needs, next, i)) by {
        admitted_the_same(limits, usage, needs, granted, more, i);
    }
    assert forall|i: int| 0 <= i <= granted.len() && #[trigger] next[i]
        implies stays_within(limits, ahead(usage, needs, next, (i + 1) as nat), needs[i]) by {
        the_past_stays_put(limits, usage, needs, granted, more, i as nat);
        if i < granted.len() {
            the_past_stays_put(limits, usage, needs, granted, more, (i + 1) as nat);
        }
    }
}

pub(crate) fn arrive(limits: Limits, usage: Usage, queue: &[Need], need: Need) -> (r: Option<Usage>)
    ensures
        r is Some <==> (forall|j: int| 0 <= j < queue@.len() ==> !hits_spec(#[trigger] short_spec(limits, usage, queue@[j]), need))
            && !any_spec(short_spec(limits, usage, need))
            && usage.memory_mib + need.memory_mib <= u64::MAX,
        r matches Some(after) ==> after == taken(usage, need)
            && stays_within(limits, after, need)
            && (within(limits, usage) ==> within(limits, after)),
{
    let mut blocked = Short { count: false, memory: false, macos: false };
    let mut index = 0;
    while index < queue.len()
        invariant
            index <= queue@.len(),
            blocked == waiting(limits, usage, queue@, index as nat),
        decreases queue@.len() - index,
    {
        blocked.add(short(limits, usage, queue[index]));
        index += 1;
    }
    proof {
        waiting_hits(limits, usage, queue@, queue@.len(), need);
    }
    admit(limits, usage, blocked, need)
}

pub(crate) fn grant(limits: Limits, usage: Usage, needs: &[Need]) -> (r: (Usage, Vec<bool>))
    ensures
        granted_in_order(limits, usage, needs@, r.1@),
        forall|i: int, j: int| 0 <= j < i < needs@.len() && !#[trigger] r.1@[j] && #[trigger] r.1@[i]
            ==> !hits_spec(short_spec(limits, ahead(usage, needs@, r.1@, j as nat), needs@[j]), needs@[i]),
        forall|i: int| 0 <= i < needs@.len() && #[trigger] r.1@[i]
            ==> stays_within(limits, ahead(usage, needs@, r.1@, (i + 1) as nat), needs@[i]),
        r.0 == ahead(usage, needs@, r.1@, needs@.len()),
        within(limits, usage) ==> within(limits, r.0),
{
    let mut current = usage;
    let mut blocked = Short { count: false, memory: false, macos: false };
    let mut granted: Vec<bool> = Vec::new();
    let mut index = 0;
    while index < needs.len()
        invariant
            index <= needs@.len(),
            granted@.len() == index,
            current == ahead(usage, needs@, granted@, index as nat),
            blocked == passed_over(limits, usage, needs@, granted@, index as nat),
            forall|i: int| 0 <= i < index ==> (#[trigger] granted@[i] <==> admitted_at(limits, usage, needs@, granted@, i)),
            forall|i: int| 0 <= i < index && #[trigger] granted@[i]
                ==> stays_within(limits, ahead(usage, needs@, granted@, (i + 1) as nat), needs@[i]),
            within(limits, usage) ==> within(limits, current),
        decreases needs@.len() - index,
    {
        let need = needs[index];
        let ghost before = granted@;
        proof {
            passed_over_hits(limits, usage, needs@, before, index as nat, need);
        }
        let more = match admit(limits, current, blocked, need) {
            Some(after) => {
                current = after;
                true
            },
            None => {
                blocked.add(short(limits, current, need));
                false
            },
        };
        granted.push(more);
        proof {
            assert(more == admitted_at(limits, usage, needs@, before, index as int));
            a_decision_keeps_the_order(limits, usage, needs@, before, more);
            the_past_stays_put(limits, usage, needs@, before, more, index as nat);
        }
        index += 1;
    }
    (current, granted)
}

pub(crate) open spec fn releasable(usage: Usage, need: Need) -> bool {
    &&& usage.running >= 1
    &&& usage.memory_mib >= need.memory_mib
    &&& need.macos ==> usage.macos >= 1
}

pub(crate) open spec fn returned(usage: Usage, need: Need, after: Usage) -> bool {
    if releasable(usage, need) {
        &&& after.running == usage.running - 1
        &&& after.macos == usage.macos - if need.macos { 1int } else { 0int }
        &&& after.memory_mib == usage.memory_mib - need.memory_mib
    } else {
        after == usage
    }
}

pub(crate) fn release(usage: Usage, need: Need) -> (r: Usage)
    ensures
        returned(usage, need, r),
{
    if usage.running == 0 || usage.memory_mib < need.memory_mib || (need.macos && usage.macos == 0) {
        return usage;
    }
    Usage {
        running: usage.running - 1,
        macos: if need.macos { usage.macos - 1 } else { usage.macos },
        memory_mib: usage.memory_mib - need.memory_mib,
    }
}

pub(crate) open spec fn memory_of(held: Seq<Need>) -> int
    decreases held.len(),
{
    if held.len() == 0 {
        0
    } else {
        memory_of(held.drop_last()) + held.last().memory_mib
    }
}

pub(crate) open spec fn macos_of(held: Seq<Need>) -> int
    decreases held.len(),
{
    if held.len() == 0 {
        0
    } else {
        macos_of(held.drop_last()) + if held.last().macos { 1int } else { 0int }
    }
}

pub(crate) open spec fn sound(limits: Limits, usage: Usage, held: Seq<Need>) -> bool {
    &&& usage.running == held.len()
    &&& usage.macos == macos_of(held)
    &&& usage.memory_mib == memory_of(held)
    &&& within(limits, usage)
}

pub(crate) open spec fn chosen(needs: Seq<Need>, granted: Seq<bool>, n: nat) -> Seq<Need>
    decreases n,
{
    if n == 0 {
        Seq::empty()
    } else if granted[n - 1] {
        chosen(needs, granted, (n - 1) as nat).push(needs[n - 1])
    } else {
        chosen(needs, granted, (n - 1) as nat)
    }
}

proof fn holding_more(held: Seq<Need>, need: Need)
    ensures
        memory_of(held.push(need)) == memory_of(held) + need.memory_mib,
        macos_of(held.push(need)) == macos_of(held) + if need.macos { 1int } else { 0int },
{
    assert(held.push(need).drop_last() =~= held);
}

proof fn holding_nothing_negative(held: Seq<Need>)
    ensures
        memory_of(held) >= 0,
        macos_of(held) >= 0,
    decreases held.len(),
{
    if held.len() > 0 {
        holding_nothing_negative(held.drop_last());
    }
}

proof fn letting_go(held: Seq<Need>, i: int)
    requires
        0 <= i < held.len(),
    ensures
        memory_of(held) == memory_of(held.remove(i)) + held[i].memory_mib,
        macos_of(held) == macos_of(held.remove(i)) + if held[i].macos { 1int } else { 0int },
    decreases held.len(),
{
    if i == held.len() - 1 {
        assert(held.remove(i) =~= held.drop_last());
    } else {
        letting_go(held.drop_last(), i);
        assert(held.remove(i).drop_last() =~= held.drop_last().remove(i));
    }
}

pub(crate) proof fn an_idle_host_is_sound(limits: Limits)
    ensures
        sound(limits, Usage { running: 0, macos: 0, memory_mib: 0 }, Seq::empty()),
{
}

pub(crate) proof fn an_arrival_keeps_the_ledger_sound(limits: Limits, usage: Usage, held: Seq<Need>, need: Need)
    requires
        sound(limits, usage, held),
        !any_spec(short_spec(limits, usage, need)),
        usage.memory_mib + need.memory_mib <= u64::MAX,
    ensures
        sound(limits, taken(usage, need), held.push(need)),
{
    holding_more(held, need);
}

proof fn a_pass_so_far_keeps_the_ledger_sound(limits: Limits, usage: Usage, held: Seq<Need>, needs: Seq<Need>, granted: Seq<bool>, n: nat)
    requires
        sound(limits, usage, held),
        granted_in_order(limits, usage, needs, granted),
        n <= needs.len(),
    ensures
        sound(limits, ahead(usage, needs, granted, n), held + chosen(needs, granted, n)),
    decreases n,
{
    if n > 0 {
        a_pass_so_far_keeps_the_ledger_sound(limits, usage, held, needs, granted, (n - 1) as nat);
        let i = n - 1;
        if granted[i] {
            assert(admitted_at(limits, usage, needs, granted, i));
            an_arrival_keeps_the_ledger_sound(limits, ahead(usage, needs, granted, i as nat), held + chosen(needs, granted, i as nat), needs[i]);
            assert((held + chosen(needs, granted, i as nat)).push(needs[i]) =~= held + chosen(needs, granted, n));
        }
    }
}

pub(crate) proof fn a_pass_keeps_the_ledger_sound(limits: Limits, usage: Usage, held: Seq<Need>, needs: Seq<Need>, granted: Seq<bool>)
    requires
        sound(limits, usage, held),
        granted_in_order(limits, usage, needs, granted),
    ensures
        sound(limits, ahead(usage, needs, granted, needs.len()), held + chosen(needs, granted, needs.len())),
{
    a_pass_so_far_keeps_the_ledger_sound(limits, usage, held, needs, granted, needs.len());
}

pub(crate) proof fn a_release_of_a_held_slot_never_underflows(limits: Limits, usage: Usage, held: Seq<Need>, i: int, after: Usage)
    requires
        sound(limits, usage, held),
        0 <= i < held.len(),
        returned(usage, held[i], after),
    ensures
        releasable(usage, held[i]),
        sound(limits, after, held.remove(i)),
{
    letting_go(held, i);
    holding_nothing_negative(held.remove(i));
}

}
