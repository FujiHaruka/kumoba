use aho_corasick::{AhoCorasick, Input};
use vstd::prelude::*;

verus! {

#[cfg(verus_keep_ghost)]
#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExAhoCorasick(AhoCorasick);

pub(crate) open spec fn ends_with(text: Seq<u8>, pattern: Seq<u8>, k: int) -> bool {
    &&& 0 <= k <= text.len()
    &&& k <= pattern.len()
    &&& forall|j: int| 0 <= j < k ==> #[trigger] pattern[j] == text[text.len() - k + j]
}

pub(crate) open spec fn border(pattern: Seq<u8>, n: int, k: int) -> bool {
    k < n <= pattern.len() && ends_with(pattern.subrange(0, n), pattern, k)
}

pub(crate) open spec fn longest_border(pattern: Seq<u8>, n: int, k: int) -> bool {
    border(pattern, n, k) && forall|other: int| #[trigger] border(pattern, n, other) ==> other <= k
}

pub(crate) open spec fn failure(pattern: Seq<u8>, table: Seq<usize>) -> bool {
    table.len() == pattern.len() && forall|i: int|
        0 <= i < pattern.len() ==> longest_border(pattern, i + 1, #[trigger] table[i] as int)
}

pub(crate) open spec fn held(text: Seq<u8>, pattern: Seq<u8>, k: int) -> bool {
    k < pattern.len() && ends_with(text, pattern, k)
}

pub(crate) open spec fn longest_held(text: Seq<u8>, pattern: Seq<u8>, k: int) -> bool {
    held(text, pattern, k) && forall|other: int| #[trigger] held(text, pattern, other) ==> other <= k
}

pub(crate) open spec fn occurs(haystack: Seq<u8>, start: int, pattern: Seq<u8>) -> bool {
    &&& 0 <= start
    &&& start + pattern.len() <= haystack.len()
    &&& forall|j: int| 0 <= j < pattern.len() ==> #[trigger] pattern[j] == haystack[start + j]
}

pub(crate) open spec fn settled(input: Seq<u8>, rest: Seq<u8>, patterns: Seq<Seq<u8>>, boundary: int) -> bool {
    forall|start: int, index: int|
        start < boundary && 0 <= index < patterns.len() && #[trigger] occurs(input + rest, start, patterns[index])
            ==> start + patterns[index].len() <= input.len()
}

pub(crate) open spec fn leftmost_longest(haystack: Seq<u8>, patterns: Seq<Seq<u8>>, from: int, start: int, index: int) -> bool {
    &&& from <= start
    &&& 0 <= index < patterns.len()
    &&& occurs(haystack, start, patterns[index])
    &&& forall|at: int, other: int|
        from <= at < start && 0 <= other < patterns.len() ==> !#[trigger] occurs(haystack, at, patterns[other])
    &&& forall|other: int|
        0 <= other < patterns.len() && #[trigger] occurs(haystack, start, patterns[other]) ==> patterns[other].len()
            < patterns[index].len() || (patterns[other].len() == patterns[index].len() && index <= other)
}

pub(crate) open spec fn none_from(haystack: Seq<u8>, patterns: Seq<Seq<u8>>, from: int) -> bool {
    forall|at: int, other: int|
        from <= at && 0 <= other < patterns.len() ==> !#[trigger] occurs(haystack, at, patterns[other])
}

pub(crate) open spec fn nonempty(patterns: Seq<Seq<u8>>) -> bool {
    forall|i: int| 0 <= i < patterns.len() ==> #[trigger] patterns[i].len() > 0
}

pub(crate) open spec fn reports(haystack: Seq<u8>, patterns: Seq<Seq<u8>>, from: int, hit: Option<(usize, usize, usize)>) -> bool {
    match hit {
        Some((start, end, index)) => leftmost_longest(haystack, patterns, from, start as int, index as int)
            && end == start + patterns[index as int].len(),
        None => none_from(haystack, patterns, from),
    }
}

pub(crate) open spec fn texts(slices: Seq<&[u8]>) -> Seq<Seq<u8>> {
    slices.map_values(|slice: &[u8]| slice@)
}

pub(crate) uninterp spec fn patterns(matcher: AhoCorasick) -> Seq<Seq<u8>>;

pub(crate) open spec fn pats(matcher: Option<&AhoCorasick>) -> Seq<Seq<u8>> {
    match matcher {
        Some(matcher) => patterns(*matcher),
        None => Seq::empty(),
    }
}

pub(crate) open spec fn tables_fit(values: Seq<Seq<u8>>, borders: Seq<Borders>) -> bool {
    &&& values.len() == borders.len()
    &&& forall|k: int| 0 <= k < values.len() ==> values[k].len() > 0 && failure(values[k], #[trigger] borders[k]@)
}

#[verifier::external_body]
fn find(matcher: &AhoCorasick, haystack: &[u8], from: usize) -> (hit: Option<(usize, usize, usize)>)
    ensures
        hit matches Some((start, end, index)) ==> from <= start <= end <= haystack.len() && index < patterns(*matcher).len(),
        nonempty(patterns(*matcher)) ==> reports(haystack@, patterns(*matcher), from as int, hit),
{
    if from > haystack.len() {
        return None;
    }
    matcher
        .find(Input::new(haystack).span(from..haystack.len()))
        .map(|found| (found.start(), found.end(), found.pattern().as_usize()))
}

proof fn shorter_is_a_border(text: Seq<u8>, pattern: Seq<u8>, m: int, k: int)
    requires
        ends_with(text, pattern, m),
        ends_with(text, pattern, k),
        k < m,
    ensures
        border(pattern, m, k),
{
    let prefix = pattern.subrange(0, m);
    assert forall|j: int| 0 <= j < k implies #[trigger] pattern[j] == prefix[prefix.len() - k + j] by {
        assert(pattern[m - k + j] == text[text.len() - m + (m - k + j)]);
        assert(pattern[j] == text[text.len() - k + j]);
    }
}

proof fn border_of_a_match(text: Seq<u8>, pattern: Seq<u8>, m: int, k: int)
    requires
        ends_with(text, pattern, m),
        border(pattern, m, k),
    ensures
        ends_with(text, pattern, k),
{
    let prefix = pattern.subrange(0, m);
    assert forall|j: int| 0 <= j < k implies #[trigger] pattern[j] == text[text.len() - k + j] by {
        assert(pattern[j] == prefix[prefix.len() - k + j]);
        assert(pattern[m - k + j] == text[text.len() - m + (m - k + j)]);
    }
}

proof fn one_more_byte(text: Seq<u8>, pattern: Seq<u8>, byte: u8, k: int)
    requires
        0 <= k,
    ensures
        ends_with(text.push(byte), pattern, k + 1) == (ends_with(text, pattern, k) && k < pattern.len() && pattern[k] == byte),
{
    let longer = text.push(byte);
    if ends_with(longer, pattern, k + 1) {
        assert forall|j: int| 0 <= j < k implies #[trigger] pattern[j] == text[text.len() - k + j] by {
            assert(pattern[j] == longer[longer.len() - (k + 1) + j]);
        }
        assert(pattern[k] == longer[longer.len() - (k + 1) + k]);
    }
    if ends_with(text, pattern, k) && k < pattern.len() && pattern[k] == byte {
        assert forall|j: int| 0 <= j < k + 1 implies #[trigger] pattern[j] == longer[longer.len() - (k + 1) + j] by {
            if j < k {
                assert(pattern[j] == text[text.len() - k + j]);
            }
        }
    }
}

fn advance(
    pattern: &[u8],
    table: &[usize],
    matched: usize,
    byte: u8,
    Ghost(text): Ghost<Seq<u8>>,
    Ghost(bound): Ghost<int>,
) -> (r: usize)
    requires
        matched < bound <= pattern.len(),
        table.len() == pattern.len(),
        forall|i: int| 0 <= i < table.len() ==> #[trigger] table@[i] <= i,
    ensures
        r <= matched + 1,
        ({
            &&& forall|i: int| 0 <= i < matched ==> longest_border(pattern@, i + 1, #[trigger] table@[i] as int)
            &&& ends_with(text, pattern@, matched as int)
            &&& forall|k: int| #[trigger] ends_with(text, pattern@, k) && k < bound ==> k <= matched
        }) ==> ({
            &&& ends_with(text.push(byte), pattern@, r as int)
            &&& forall|k: int| #[trigger] ends_with(text.push(byte), pattern@, k) && k <= bound ==> k <= r
        }),
{
    let ghost valid = {
        &&& forall|i: int| 0 <= i < matched ==> longest_border(pattern@, i + 1, #[trigger] table@[i] as int)
        &&& ends_with(text, pattern@, matched as int)
        &&& forall|k: int| #[trigger] ends_with(text, pattern@, k) && k < bound ==> k <= matched
    };
    let mut m = matched;
    while m > 0 && byte != pattern[m]
        invariant
            m <= matched < bound <= pattern.len(),
            table.len() == pattern.len(),
            forall|i: int| 0 <= i < table.len() ==> #[trigger] table@[i] <= i,
            valid ==> forall|i: int| 0 <= i < matched ==> longest_border(pattern@, i + 1, #[trigger] table@[i] as int),
            valid ==> ends_with(text, pattern@, matched as int),
            valid ==> forall|k: int| #[trigger] ends_with(text, pattern@, k) && k < bound ==> k <= matched,
            valid ==> ends_with(text, pattern@, m as int),
            valid ==> forall|k: int| m < k <= matched && #[trigger] ends_with(text, pattern@, k) ==> pattern@[k] != byte,
        decreases m,
    {
        proof {
            if valid {
                let next = table@[m - 1] as int;
                assert(longest_border(pattern@, (m - 1) + 1, table@[m - 1] as int));
                border_of_a_match(text, pattern@, m as int, next);
                assert forall|k: int| next < k <= matched && #[trigger] ends_with(text, pattern@, k) implies pattern@[k] != byte by {
                    if k < m {
                        shorter_is_a_border(text, pattern@, m as int, k);
                    }
                }
            }
        }
        m = table[m - 1];
    }
    let ghost stopped = m;
    if byte == pattern[m] {
        m += 1;
    }
    proof {
        if valid {
            let longer = text.push(byte);
            if byte == pattern@[stopped as int] {
                one_more_byte(text, pattern@, byte, stopped as int);
            }
            assert forall|k: int| #[trigger] ends_with(longer, pattern@, k) && k <= bound implies k <= m by {
                if k > 0 {
                    one_more_byte(text, pattern@, byte, k - 1);
                }
            }
        }
    }
    m
}

pub(crate) struct Borders {
    table: Vec<usize>,
}

impl View for Borders {
    type V = Seq<usize>;

    closed spec fn view(&self) -> Seq<usize> {
        self.table@
    }
}

impl Borders {
    #[verifier::type_invariant]
    spec fn small(self) -> bool {
        forall|i: int| 0 <= i < self.table.len() ==> #[trigger] self.table@[i] <= i
    }

    pub(crate) fn new(pattern: &[u8]) -> (r: Self)
        ensures
            failure(pattern@, r@),
    {
        let n = pattern.len();
        let mut table = vec![0usize; n];
        if n == 0 {
            return Borders { table };
        }
        proof {
            assert forall|other: int| #[trigger] border(pattern@, 1, other) implies other <= 0 by {}
            assert(longest_border(pattern@, 1int, table@[0] as int));
        }
        let mut i = 1;
        while i < n
            invariant
                1 <= i <= n == pattern.len(),
                table.len() == n,
                forall|j: int| 0 <= j < n ==> #[trigger] table@[j] <= j,
                forall|j: int| 0 <= j < i ==> longest_border(pattern@, j + 1, #[trigger] table@[j] as int),
            decreases n - i,
        {
            let matched = table[i - 1];
            let ghost text = pattern@.subrange(0, i as int);
            proof {
                assert(longest_border(pattern@, (i - 1) + 1, table@[i - 1] as int));
                assert forall|k: int| #[trigger] ends_with(text, pattern@, k) && k < i implies k <= matched by {
                    assert(border(pattern@, i as int, k));
                }
            }
            let r = advance(pattern, &table, matched, pattern[i], Ghost(text), Ghost(i as int));
            proof {
                assert(text.push(pattern@[i as int]) =~= pattern@.subrange(0, i + 1));
                assert forall|other: int| #[trigger] border(pattern@, i + 1, other) implies other <= r by {
                    assert(ends_with(text.push(pattern@[i as int]), pattern@, other));
                }
            }
            table[i] = r;
            i += 1;
        }
        Borders { table }
    }

    pub(crate) fn overlap(&self, pattern: &[u8], input: &[u8]) -> (r: usize)
        ensures
            r <= input.len(),
            pattern.len() > 0 && failure(pattern@, self@) ==> longest_held(input@, pattern@, r as int),
    {
        proof {
            use_type_invariant(self);
        }
        if pattern.is_empty() || pattern.len() != self.table.len() {
            return input.len();
        }
        let ghost valid = failure(pattern@, self@);
        let mut matched: usize = 0;
        let mut j: usize = 0;
        proof {
            assert forall|other: int| #[trigger] held(input@.subrange(0, 0), pattern@, other) implies other <= 0 by {}
        }
        while j < input.len()
            invariant
                j <= input.len(),
                matched <= j,
                matched < pattern.len(),
                self.table.len() == pattern.len(),
                forall|i: int| 0 <= i < self.table.len() ==> #[trigger] self.table@[i] <= i,
                valid == failure(pattern@, self@),
                valid ==> longest_held(input@.subrange(0, j as int), pattern@, matched as int),
            decreases input.len() - j,
        {
            let ghost text = input@.subrange(0, j as int);
            proof {
                if valid {
                    assert forall|k: int| #[trigger] ends_with(text, pattern@, k) && k < pattern.len() implies k <= matched by {
                        assert(held(text, pattern@, k));
                    }
                }
            }
            let next = advance(pattern, &self.table, matched, input[j], Ghost(text), Ghost(pattern.len() as int));
            proof {
                assert(text.push(input@[j as int]) =~= input@.subrange(0, j + 1));
            }
            if next == pattern.len() {
                let reset = self.table[next - 1];
                proof {
                    if valid {
                        let longer = input@.subrange(0, j + 1);
                        assert(longest_border(pattern@, (next - 1) + 1, self.table@[next - 1] as int));
                        assert(pattern@.subrange(0, pattern.len() as int) =~= pattern@);
                        border_of_a_match(longer, pattern@, next as int, reset as int);
                        assert forall|other: int| #[trigger] held(longer, pattern@, other) implies other <= reset by {
                            shorter_is_a_border(longer, pattern@, next as int, other);
                        }
                    }
                }
                matched = reset;
            } else {
                proof {
                    if valid {
                        let longer = input@.subrange(0, j + 1);
                        assert forall|other: int| #[trigger] held(longer, pattern@, other) implies other <= next by {
                            assert(ends_with(longer, pattern@, other));
                        }
                    }
                }
                matched = next;
            }
            j += 1;
        }
        proof {
            assert(input@.subrange(0, input.len() as int) =~= input@);
        }
        matched
    }
}

proof fn a_secret_cut_by_the_end_is_held_back(input: Seq<u8>, rest: Seq<u8>, secret: Seq<u8>, start: int, kept: int)
    requires
        0 <= kept,
        forall|other: int| #[trigger] held(input, secret, other) ==> other <= kept,
        occurs(input + rest, start, secret),
        input.len() < start + secret.len(),
    ensures
        input.len() - kept <= start,
{
    if start < input.len() {
        let k = input.len() - start;
        let whole = input + rest;
        assert forall|j: int| 0 <= j < k implies #[trigger] secret[j] == input[input.len() - k + j] by {
            assert(secret[j] == whole[start + j]);
        }
        assert(held(input, secret, k));
    }
}

pub(crate) fn hold(values: &[&[u8]], borders: &[Borders], input: &[u8]) -> (r: usize)
    ensures
        r <= input.len(),
        tables_fit(texts(values@), borders@) ==> {
            &&& r == 0 || exists|k: int| 0 <= k < values.len() && #[trigger] held(input@, values@[k]@, r as int)
            &&& forall|k: int, other: int| 0 <= k < values.len() && #[trigger] held(input@, values@[k]@, other) ==> other <= r
            &&& forall|rest: Seq<u8>| #[trigger] settled(input@, rest, texts(values@), input.len() - r)
        },
{
    if values.len() != borders.len() {
        return input.len();
    }
    let ghost fit = tables_fit(texts(values@), borders@);
    let mut retained: usize = 0;
    let mut k: usize = 0;
    while k < values.len()
        invariant
            k <= values.len() == borders.len(),
            retained <= input.len(),
            fit == tables_fit(texts(values@), borders@),
            fit ==> retained == 0 || exists|i: int| 0 <= i < k && #[trigger] held(input@, values@[i]@, retained as int),
            fit ==> forall|i: int, other: int| 0 <= i < k && #[trigger] held(input@, values@[i]@, other) ==> other <= retained,
        decreases values.len() - k,
    {
        let one = borders[k].overlap(values[k], input);
        proof {
            if fit {
                assert(texts(values@)[k as int] == values@[k as int]@);
                assert(failure(values@[k as int]@, borders@[k as int]@));
            }
        }
        if one > retained {
            retained = one;
        }
        k += 1;
    }
    proof {
        if fit {
            let ps = texts(values@);
            assert forall|rest: Seq<u8>| #[trigger] settled(input@, rest, ps, input.len() - retained) by {
                assert forall|start: int, index: int|
                    start < input.len() - retained && 0 <= index < ps.len() && #[trigger] occurs(input@ + rest, start, ps[index])
                    implies start + ps[index].len() <= input.len() by {
                    if start + ps[index].len() > input.len() {
                        assert(ps[index] == values@[index]@);
                        a_secret_cut_by_the_end_is_held_back(input@, rest, ps[index], start, retained as int);
                    }
                }
            }
        }
    }
    retained
}

proof fn only_one_leftmost_longest(haystack: Seq<u8>, patterns: Seq<Seq<u8>>, from: int, s1: int, i1: int, s2: int, i2: int)
    requires
        leftmost_longest(haystack, patterns, from, s1, i1),
        leftmost_longest(haystack, patterns, from, s2, i2),
    ensures
        s1 == s2 && i1 == i2,
{
    if s1 < s2 {
        assert(!occurs(haystack, s1, patterns[i1]));
    }
    if s2 < s1 {
        assert(!occurs(haystack, s2, patterns[i2]));
    }
    assert(occurs(haystack, s1, patterns[i2]));
    assert(occurs(haystack, s2, patterns[i1]));
}

proof fn occurs_inside(input: Seq<u8>, rest: Seq<u8>, at: int, pattern: Seq<u8>)
    requires
        at + pattern.len() <= input.len(),
    ensures
        occurs(input + rest, at, pattern) == occurs(input, at, pattern),
{
    let whole = input + rest;
    if occurs(whole, at, pattern) {
        assert forall|j: int| 0 <= j < pattern.len() implies #[trigger] pattern[j] == input[at + j] by {
            assert(pattern[j] == whole[at + j]);
        }
    }
    if occurs(input, at, pattern) {
        assert forall|j: int| 0 <= j < pattern.len() implies #[trigger] pattern[j] == whole[at + j] by {
            assert(pattern[j] == input[at + j]);
        }
    }
}

proof fn lift(input: Seq<u8>, rest: Seq<u8>, patterns: Seq<Seq<u8>>, from: int, start: int, index: int, boundary: int)
    requires
        settled(input, rest, patterns, boundary),
        leftmost_longest(input, patterns, from, start, index),
        start < boundary,
    ensures
        leftmost_longest(input + rest, patterns, from, start, index),
{
    let whole = input + rest;
    occurs_inside(input, rest, start, patterns[index]);
    assert forall|at: int, other: int| from <= at < start && 0 <= other < patterns.len() implies !#[trigger] occurs(whole, at, patterns[other]) by {
        if occurs(whole, at, patterns[other]) {
            occurs_inside(input, rest, at, patterns[other]);
        }
    }
    assert forall|other: int| 0 <= other < patterns.len() && #[trigger] occurs(whole, start, patterns[other]) implies patterns[other].len()
        < patterns[index].len() || (patterns[other].len() == patterns[index].len() && index <= other) by {
        occurs_inside(input, rest, start, patterns[other]);
    }
}

proof fn lift_gap(input: Seq<u8>, rest: Seq<u8>, patterns: Seq<Seq<u8>>, from: int, to: int)
    requires
        settled(input, rest, patterns, to),
        forall|at: int, other: int|
            from <= at < to && 0 <= other < patterns.len() ==> !#[trigger] occurs(input, at, patterns[other]),
    ensures
        forall|at: int, other: int|
            from <= at < to && 0 <= other < patterns.len() ==> !#[trigger] occurs(input + rest, at, patterns[other]),
{
    assert forall|at: int, other: int| from <= at < to && 0 <= other < patterns.len() implies !#[trigger] occurs(input + rest, at, patterns[other]) by {
        if occurs(input + rest, at, patterns[other]) {
            occurs_inside(input, rest, at, patterns[other]);
        }
    }
}

proof fn occurs_shifted(haystack: Seq<u8>, cut: int, at: int, pattern: Seq<u8>)
    requires
        0 <= cut <= haystack.len(),
        0 <= at,
    ensures
        occurs(haystack, at + cut, pattern) == occurs(haystack.subrange(cut, haystack.len() as int), at, pattern),
{
    let tail = haystack.subrange(cut, haystack.len() as int);
    if occurs(haystack, at + cut, pattern) {
        assert forall|j: int| 0 <= j < pattern.len() implies #[trigger] pattern[j] == tail[at + j] by {
            assert(pattern[j] == haystack[at + cut + j]);
        }
    }
    if occurs(tail, at, pattern) {
        assert forall|j: int| 0 <= j < pattern.len() implies #[trigger] pattern[j] == haystack[at + cut + j] by {
            assert(pattern[j] == tail[at + j]);
        }
    }
}

proof fn leftmost_longest_shifted(haystack: Seq<u8>, patterns: Seq<Seq<u8>>, cut: int, from: int, start: int, index: int)
    requires
        0 <= cut <= from,
        cut <= haystack.len(),
    ensures
        leftmost_longest(haystack, patterns, from, start, index)
            == leftmost_longest(haystack.subrange(cut, haystack.len() as int), patterns, from - cut, start - cut, index),
{
    let tail = haystack.subrange(cut, haystack.len() as int);
    if 0 <= index < patterns.len() && from <= start {
        occurs_shifted(haystack, cut, start - cut, patterns[index]);
        if leftmost_longest(haystack, patterns, from, start, index) {
            assert forall|at: int, other: int| from - cut <= at < start - cut && 0 <= other < patterns.len()
                implies !#[trigger] occurs(tail, at, patterns[other]) by {
                occurs_shifted(haystack, cut, at, patterns[other]);
            }
            assert forall|other: int| 0 <= other < patterns.len() && #[trigger] occurs(tail, start - cut, patterns[other])
                implies patterns[other].len() < patterns[index].len() || (patterns[other].len() == patterns[index].len() && index <= other) by {
                occurs_shifted(haystack, cut, start - cut, patterns[other]);
            }
        }
        if leftmost_longest(tail, patterns, from - cut, start - cut, index) {
            assert forall|at: int, other: int| from <= at < start && 0 <= other < patterns.len()
                implies !#[trigger] occurs(haystack, at, patterns[other]) by {
                occurs_shifted(haystack, cut, at - cut, patterns[other]);
            }
            assert forall|other: int| 0 <= other < patterns.len() && #[trigger] occurs(haystack, start, patterns[other])
                implies patterns[other].len() < patterns[index].len() || (patterns[other].len() == patterns[index].len() && index <= other) by {
                occurs_shifted(haystack, cut, start - cut, patterns[other]);
            }
        }
    }
}

fn append(out: &mut Vec<u8>, bytes: &[u8], limit: usize) -> (fits: bool)
    requires
        old(out).len() <= limit,
    ensures
        fits == (old(out).len() + bytes.len() <= limit),
        final(out)@ == if fits { old(out)@ + bytes@ } else { old(out)@ },
        final(out).len() <= limit,
{
    if bytes.len() > limit - out.len() {
        return false;
    }
    out.extend_from_slice(bytes);
    proof {
        assert(out@ =~= old(out)@ + bytes@);
    }
    true
}

fn emit(
    matcher: Option<&AhoCorasick>,
    replacements: &[&[u8]],
    input: &[u8],
    covered: usize,
    boundary: usize,
    limit: usize,
    capacity: usize,
) -> (r: Option<(Vec<u8>, usize)>)
    requires
        covered <= input.len(),
        boundary <= input.len(),
    ensures
        r matches Some((out, open)) ==> out.len() <= limit && open <= input.len() - boundary,
{
    let mut out: Vec<u8> = Vec::with_capacity(capacity);
    let mut end: usize = covered;
    if let Some(searcher) = matcher {
        let mut start: usize = 0;
        let mut found = find(searcher, input, start);
        while match found {
            Some((at, _, _)) => at < boundary,
            None => false,
        }
            invariant
                start <= end <= input.len(),
                start <= boundary <= input.len(),
                out.len() <= limit,
                found matches Some((at, stop, index)) ==> start <= at <= stop <= input.len(),
            decreases input.len() - start,
        {
            let (at, stop, index) = found.unwrap();
            if stop <= at || index >= replacements.len() {
                return None;
            }
            if at < end {
                if stop > end {
                    if !append(&mut out, replacements[index], limit) {
                        return None;
                    }
                    end = stop;
                }
            } else {
                if !append(&mut out, &input[end..at], limit) {
                    return None;
                }
                if !append(&mut out, replacements[index], limit) {
                    return None;
                }
                end = stop;
            }
            start = at + 1;
            found = find(searcher, input, start);
        }
    }
    if end < boundary {
        if !append(&mut out, &input[end..boundary], limit) {
            return None;
        }
        end = boundary;
    }
    Some((out, end - boundary))
}

pub(crate) fn scan(
    matcher: Option<&AhoCorasick>,
    values: &[&[u8]],
    borders: &[Borders],
    replacements: &[&[u8]],
    input: &[u8],
    covered: usize,
    limit: usize,
) -> (r: Option<(Vec<u8>, usize, usize)>)
    ensures
        r matches Some((out, consumed, open)) ==> out.len() <= limit && consumed + open <= input.len(),
{
    if covered > input.len() {
        return None;
    }
    let retained = hold(values, borders, input);
    let boundary = input.len() - retained;
    let (out, open) = emit(matcher, replacements, input, covered, boundary, limit, 0)?;
    Some((out, boundary, open))
}

pub(crate) fn replace(
    matcher: Option<&AhoCorasick>,
    replacements: &[&[u8]],
    bytes: &[u8],
    covered: usize,
    limit: usize,
) -> (r: Option<Vec<u8>>)
    ensures
        r matches Some(out) ==> out.len() <= limit,
{
    if covered > bytes.len() {
        return None;
    }
    let capacity = if bytes.len() < limit { bytes.len() } else { limit };
    let (out, _) = emit(matcher, replacements, bytes, covered, bytes.len(), limit, capacity)?;
    Some(out)
}
}

#[cfg(test)]
mod tests {
    use super::*;
    use aho_corasick::{AhoCorasickBuilder, MatchKind};

    fn leftmost_longest(
        haystack: &[u8],
        patterns: &[Vec<u8>],
        from: usize,
    ) -> Option<(usize, usize, usize)> {
        (from..haystack.len()).find_map(|start| {
            patterns
                .iter()
                .enumerate()
                .filter(|(_, pattern)| haystack[start..].starts_with(pattern))
                .min_by_key(|(index, pattern)| (usize::MAX - pattern.len(), *index))
                .map(|(index, pattern)| (start, start + pattern.len(), index))
        })
    }

    fn roll(seed: &mut u64, bound: usize) -> usize {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        usize::try_from(*seed % bound as u64).unwrap()
    }

    fn word(seed: &mut u64, alphabet: usize, length: usize) -> Vec<u8> {
        (0..length)
            .map(|_| b'a' + u8::try_from(roll(seed, alphabet)).unwrap())
            .collect()
    }

    #[test]
    fn find_is_the_leftmost_longest_lowest_index_match() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        for _ in 0..2_000 {
            let alphabet = 2 + roll(&mut seed, 2);
            let count = 1 + roll(&mut seed, 12);
            let patterns: Vec<Vec<u8>> = (0..count)
                .map(|_| {
                    let length = 1 + roll(&mut seed, 10);
                    word(&mut seed, alphabet, length)
                })
                .collect();
            let length = roll(&mut seed, 80);
            let haystack = word(&mut seed, alphabet, length);
            let matcher = AhoCorasickBuilder::new()
                .match_kind(MatchKind::LeftmostLongest)
                .build(&patterns)
                .unwrap();
            for from in 0..=haystack.len() + 1 {
                assert_eq!(
                    find(&matcher, &haystack, from),
                    leftmost_longest(&haystack, &patterns, from),
                    "{patterns:?} {haystack:?} {from}"
                );
            }
        }
    }
}
