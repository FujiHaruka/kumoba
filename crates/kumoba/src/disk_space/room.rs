use vstd::prelude::*;

verus! {

pub(crate) open spec fn sum(values: Seq<u64>) -> int
    decreases values.len(),
{
    if values.len() == 0 {
        0
    } else {
        sum(values.drop_last()) + values.last()
    }
}

proof fn one_more(values: Seq<u64>, n: int)
    requires
        0 <= n < values.len(),
    ensures
        sum(values.take(n + 1)) == sum(values.take(n)) + values[n],
{
    assert(values.take(n + 1).drop_last() =~= values.take(n));
}

proof fn a_prefix_adds_up_to_no_more_than_the_whole(values: Seq<u64>, n: int)
    requires
        0 <= n <= values.len(),
    ensures
        sum(values.take(n)) <= sum(values),
    decreases values.len() - n,
{
    if n < values.len() {
        one_more(values, n);
        a_prefix_adds_up_to_no_more_than_the_whole(values, n + 1);
    } else {
        assert(values.take(n) =~= values);
    }
}

proof fn nothing_is_negative(values: Seq<u64>)
    ensures
        sum(values) >= 0,
    decreases values.len(),
{
    if values.len() > 0 {
        nothing_is_negative(values.drop_last());
    }
}

pub(crate) fn unclaimed(free_bytes: u64, still_to_write: &[u64]) -> (r: u64)
    ensures
        r == if sum(still_to_write@) >= free_bytes { 0 } else { free_bytes - sum(still_to_write@) },
{
    proof {
        nothing_is_negative(still_to_write@);
    }
    if free_bytes == 0 {
        return 0;
    }
    let mut claimed: u64 = 0;
    let mut index = 0;
    while index < still_to_write.len()
        invariant
            index <= still_to_write@.len(),
            claimed == sum(still_to_write@.take(index as int)),
            claimed < free_bytes,
        decreases still_to_write@.len() - index,
    {
        let more = still_to_write[index];
        proof {
            one_more(still_to_write@, index as int);
        }
        if more >= free_bytes - claimed {
            proof {
                a_prefix_adds_up_to_no_more_than_the_whole(still_to_write@, index + 1);
            }
            return 0;
        }
        claimed += more;
        index += 1;
    }
    proof {
        assert(still_to_write@.take(index as int) =~= still_to_write@);
    }
    free_bytes - claimed
}

}
