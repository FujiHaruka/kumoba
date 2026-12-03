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

pub(crate) open spec fn run(
    haystack: Seq<u8>,
    patterns: Seq<Seq<u8>>,
    replacements: Seq<Seq<u8>>,
    start: int,
    end: int,
) -> Seq<u8>
    decreases haystack.len() - start,
{
    if 0 <= start <= end <= haystack.len() && exists|at: int, index: int| leftmost_longest(haystack, patterns, start, at, index) {
        let (at, index) = choose|at: int, index: int| leftmost_longest(haystack, patterns, start, at, index);
        let stop = at + patterns[index].len();
        if stop <= at {
            haystack.subrange(end, haystack.len() as int)
        } else if at < end {
            if stop > end {
                replacements[index] + run(haystack, patterns, replacements, at + 1, stop)
            } else {
                run(haystack, patterns, replacements, at + 1, end)
            }
        } else {
            haystack.subrange(end, at) + replacements[index] + run(haystack, patterns, replacements, at + 1, stop)
        }
    } else {
        haystack.subrange(end, haystack.len() as int)
    }
}

pub(crate) open spec fn scrub(haystack: Seq<u8>, patterns: Seq<Seq<u8>>, replacements: Seq<Seq<u8>>) -> Seq<u8> {
    run(haystack, patterns, replacements, 0, 0)
}

#[cfg(verus_keep_ghost)]
pub(crate) enum Piece {
    Raw(int, int),
    Mark(int),
}

pub(crate) open spec fn pieces(haystack: Seq<u8>, patterns: Seq<Seq<u8>>, start: int, end: int) -> Seq<Piece>
    decreases haystack.len() - start,
{
    if 0 <= start <= end <= haystack.len() && exists|at: int, index: int| leftmost_longest(haystack, patterns, start, at, index) {
        let (at, index) = choose|at: int, index: int| leftmost_longest(haystack, patterns, start, at, index);
        let stop = at + patterns[index].len();
        if stop <= at {
            seq![Piece::Raw(end, haystack.len() as int)]
        } else if at < end {
            if stop > end {
                seq![Piece::Mark(index)] + pieces(haystack, patterns, at + 1, stop)
            } else {
                pieces(haystack, patterns, at + 1, end)
            }
        } else {
            seq![Piece::Raw(end, at), Piece::Mark(index)] + pieces(haystack, patterns, at + 1, stop)
        }
    } else {
        seq![Piece::Raw(end, haystack.len() as int)]
    }
}

pub(crate) open spec fn shown(haystack: Seq<u8>, replacements: Seq<Seq<u8>>, piece: Piece) -> Seq<u8> {
    match piece {
        Piece::Raw(low, high) => haystack.subrange(low, high),
        Piece::Mark(index) => replacements[index],
    }
}

pub(crate) open spec fn render(haystack: Seq<u8>, replacements: Seq<Seq<u8>>, parts: Seq<Piece>) -> Seq<u8>
    decreases parts.len(),
{
    if parts.len() == 0 {
        Seq::empty()
    } else {
        shown(haystack, replacements, parts[0]) + render(haystack, replacements, parts.drop_first())
    }
}

pub(crate) open spec fn misses(piece: Piece, at: int, length: int) -> bool {
    match piece {
        Piece::Raw(low, high) => high <= at || at + length <= low,
        Piece::Mark(_) => true,
    }
}

pub(crate) open spec fn covered_up_to(haystack: Seq<u8>, patterns: Seq<Seq<u8>>, start: int, end: int) -> bool {
    forall|at: int, index: int|
        at < start && 0 <= index < patterns.len() && #[trigger] occurs(haystack, at, patterns[index]) ==> at
            + patterns[index].len() <= end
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

pub(crate) open spec fn streams(
    matcher: Option<&AhoCorasick>,
    values: Seq<&[u8]>,
    borders: Seq<Borders>,
    replacements: Seq<&[u8]>,
) -> bool {
    &&& tables_fit(texts(values), borders)
    &&& pats(matcher) == texts(values)
    &&& replacements.len() == values.len()
}

pub(crate) open spec fn agrees(
    emitted: Seq<u8>,
    pending: Seq<u8>,
    covered: int,
    received: Seq<u8>,
    patterns: Seq<Seq<u8>>,
    replacements: Seq<Seq<u8>>,
) -> bool {
    forall|rest: Seq<u8>|
        emitted + run(pending + rest, patterns, replacements, 0, covered) == #[trigger] scrub(received + rest, patterns, replacements)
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

proof fn best_below(haystack: Seq<u8>, patterns: Seq<Seq<u8>>, at: int, count: int) -> (best: int)
    requires
        0 <= count <= patterns.len(),
    ensures
        (exists|other: int| 0 <= other < count && #[trigger] occurs(haystack, at, patterns[other])) ==> {
            &&& 0 <= best < count
            &&& occurs(haystack, at, patterns[best])
            &&& forall|other: int|
                0 <= other < count && #[trigger] occurs(haystack, at, patterns[other]) ==> patterns[other].len()
                    < patterns[best].len() || (patterns[other].len() == patterns[best].len() && best <= other)
        },
    decreases count,
{
    if count == 0 {
        -1
    } else {
        let earlier = best_below(haystack, patterns, at, count - 1);
        let last = count - 1;
        if occurs(haystack, at, patterns[last]) && (!(exists|other: int|
            0 <= other < last && #[trigger] occurs(haystack, at, patterns[other])) || patterns[last].len()
            > patterns[earlier].len()) {
            last
        } else {
            earlier
        }
    }
}

proof fn first_occurrence(haystack: Seq<u8>, patterns: Seq<Seq<u8>>, start: int, at: int, index: int) -> (found: (int, int))
    requires
        start <= at,
        0 <= index < patterns.len(),
        occurs(haystack, at, patterns[index]),
    ensures
        leftmost_longest(haystack, patterns, start, found.0, found.1),
    decreases at - start,
{
    if exists|before: int, other: int|
        start <= before < at && 0 <= other < patterns.len() && #[trigger] occurs(haystack, before, patterns[other]) {
        let (before, other) = choose|before: int, other: int|
            start <= before < at && 0 <= other < patterns.len() && #[trigger] occurs(haystack, before, patterns[other]);
        first_occurrence(haystack, patterns, start, before, other)
    } else {
        let best = best_below(haystack, patterns, at, patterns.len() as int);
        (at, best)
    }
}

proof fn run_at(
    haystack: Seq<u8>,
    patterns: Seq<Seq<u8>>,
    replacements: Seq<Seq<u8>>,
    start: int,
    end: int,
    at: int,
    index: int,
)
    requires
        0 <= start <= end <= haystack.len(),
        nonempty(patterns),
        leftmost_longest(haystack, patterns, start, at, index),
    ensures
        start <= at < at + patterns[index].len() <= haystack.len(),
        run(haystack, patterns, replacements, start, end) == if at < end {
            if at + patterns[index].len() > end {
                replacements[index] + run(haystack, patterns, replacements, at + 1, at + patterns[index].len())
            } else {
                run(haystack, patterns, replacements, at + 1, end)
            }
        } else {
            haystack.subrange(end, at) + replacements[index] + run(
                haystack,
                patterns,
                replacements,
                at + 1,
                at + patterns[index].len(),
            )
        },
        pieces(haystack, patterns, start, end) == if at < end {
            if at + patterns[index].len() > end {
                seq![Piece::Mark(index)] + pieces(haystack, patterns, at + 1, at + patterns[index].len())
            } else {
                pieces(haystack, patterns, at + 1, end)
            }
        } else {
            seq![Piece::Raw(end, at), Piece::Mark(index)] + pieces(haystack, patterns, at + 1, at + patterns[index].len())
        },
{
    let (s, i) = choose|s: int, i: int| leftmost_longest(haystack, patterns, start, s, i);
    only_one_leftmost_longest(haystack, patterns, start, s, i, at, index);
    assert(patterns[index].len() > 0);
}

proof fn run_none(haystack: Seq<u8>, patterns: Seq<Seq<u8>>, replacements: Seq<Seq<u8>>, start: int, end: int)
    requires
        0 <= start <= end <= haystack.len(),
        forall|at: int, other: int|
            start <= at && 0 <= other < patterns.len() ==> !#[trigger] occurs(haystack, at, patterns[other]),
    ensures
        run(haystack, patterns, replacements, start, end) == haystack.subrange(end, haystack.len() as int),
        pieces(haystack, patterns, start, end) == seq![Piece::Raw(end, haystack.len() as int)],
{
    if exists|s: int, i: int| leftmost_longest(haystack, patterns, start, s, i) {
        let (s, i) = choose|s: int, i: int| leftmost_longest(haystack, patterns, start, s, i);
        assert(occurs(haystack, s, patterns[i]));
    }
}

proof fn run_skips(
    haystack: Seq<u8>,
    patterns: Seq<Seq<u8>>,
    replacements: Seq<Seq<u8>>,
    start: int,
    end: int,
    to: int,
)
    requires
        0 <= start <= end <= haystack.len(),
        start <= to <= haystack.len(),
        nonempty(patterns),
        forall|at: int, other: int|
            start <= at < to && 0 <= other < patterns.len() ==> !#[trigger] occurs(haystack, at, patterns[other]),
    ensures
        run(haystack, patterns, replacements, start, end) == if end < to {
            haystack.subrange(end, to) + run(haystack, patterns, replacements, to, to)
        } else {
            run(haystack, patterns, replacements, to, end)
        },
{
    let after = if end < to { to } else { end };
    if exists|s: int, i: int| leftmost_longest(haystack, patterns, start, s, i) {
        let (s, i) = choose|s: int, i: int| leftmost_longest(haystack, patterns, start, s, i);
        assert(occurs(haystack, s, patterns[i]));
        assert(to <= s);
        assert(leftmost_longest(haystack, patterns, to, s, i));
        run_at(haystack, patterns, replacements, start, end, s, i);
        run_at(haystack, patterns, replacements, to, after, s, i);
        if end < to {
            let stop = s + patterns[i].len();
            let tail = replacements[i] + run(haystack, patterns, replacements, s + 1, stop);
            assert(haystack.subrange(end, s) =~= haystack.subrange(end, to) + haystack.subrange(to, s));
            assert(haystack.subrange(end, s) + replacements[i] + run(haystack, patterns, replacements, s + 1, stop)
                =~= haystack.subrange(end, s) + tail);
            assert(haystack.subrange(to, s) + replacements[i] + run(haystack, patterns, replacements, s + 1, stop)
                =~= haystack.subrange(to, s) + tail);
            assert(haystack.subrange(end, s) + tail =~= haystack.subrange(end, to) + (haystack.subrange(to, s) + tail));
        }
    } else {
        if exists|s: int, i: int| leftmost_longest(haystack, patterns, to, s, i) {
            let (s, i) = choose|s: int, i: int| leftmost_longest(haystack, patterns, to, s, i);
            assert(leftmost_longest(haystack, patterns, start, s, i));
        }
        if end < to {
            assert(haystack.subrange(end, haystack.len() as int)
                =~= haystack.subrange(end, to) + haystack.subrange(to, haystack.len() as int));
        }
    }
}

proof fn run_shifted(
    haystack: Seq<u8>,
    patterns: Seq<Seq<u8>>,
    replacements: Seq<Seq<u8>>,
    cut: int,
    start: int,
    end: int,
)
    requires
        0 <= cut <= start <= end <= haystack.len(),
        nonempty(patterns),
    ensures
        run(haystack, patterns, replacements, start, end)
            == run(haystack.subrange(cut, haystack.len() as int), patterns, replacements, start - cut, end - cut),
    decreases haystack.len() - start,
{
    let tail = haystack.subrange(cut, haystack.len() as int);
    if exists|s: int, i: int| leftmost_longest(haystack, patterns, start, s, i) {
        let (s, i) = choose|s: int, i: int| leftmost_longest(haystack, patterns, start, s, i);
        let stop = s + patterns[i].len();
        leftmost_longest_shifted(haystack, patterns, cut, start, s, i);
        run_at(haystack, patterns, replacements, start, end, s, i);
        run_at(tail, patterns, replacements, start - cut, end - cut, s - cut, i);
        if s < end {
            if stop > end {
                run_shifted(haystack, patterns, replacements, cut, s + 1, stop);
            } else {
                run_shifted(haystack, patterns, replacements, cut, s + 1, end);
            }
        } else {
            run_shifted(haystack, patterns, replacements, cut, s + 1, stop);
            assert(haystack.subrange(end, s) =~= tail.subrange(end - cut, s - cut));
        }
    } else {
        let base = start - cut;
        if exists|s: int, i: int| leftmost_longest(tail, patterns, base, s, i) {
            let (s, i) = choose|s: int, i: int| leftmost_longest(tail, patterns, base, s, i);
            leftmost_longest_shifted(haystack, patterns, cut, start, s + cut, i);
        }
        assert(haystack.subrange(end, haystack.len() as int) =~= tail.subrange(end - cut, tail.len() as int));
    }
}

proof fn render_joins(haystack: Seq<u8>, replacements: Seq<Seq<u8>>, first: Seq<Piece>, second: Seq<Piece>)
    ensures
        render(haystack, replacements, first + second)
            == render(haystack, replacements, first) + render(haystack, replacements, second),
    decreases first.len(),
{
    if first.len() == 0 {
        assert(first + second =~= second);
        assert(Seq::<u8>::empty() + render(haystack, replacements, second) =~= render(haystack, replacements, second));
    } else {
        assert((first + second).drop_first() =~= first.drop_first() + second);
        render_joins(haystack, replacements, first.drop_first(), second);
        let head = shown(haystack, replacements, first[0]);
        assert(head + (render(haystack, replacements, first.drop_first()) + render(haystack, replacements, second))
            =~= (head + render(haystack, replacements, first.drop_first())) + render(haystack, replacements, second));
    }
}

proof fn render_one(haystack: Seq<u8>, replacements: Seq<Seq<u8>>, piece: Piece)
    ensures
        render(haystack, replacements, seq![piece]) == shown(haystack, replacements, piece),
{
    assert(seq![piece].drop_first() =~= Seq::<Piece>::empty());
    assert(render(haystack, replacements, Seq::<Piece>::empty()) == Seq::<u8>::empty());
    assert(shown(haystack, replacements, piece) + Seq::<u8>::empty() =~= shown(haystack, replacements, piece));
}

proof fn run_renders_pieces(haystack: Seq<u8>, patterns: Seq<Seq<u8>>, replacements: Seq<Seq<u8>>, start: int, end: int)
    requires
        0 <= start <= end <= haystack.len(),
        nonempty(patterns),
    ensures
        run(haystack, patterns, replacements, start, end)
            == render(haystack, replacements, pieces(haystack, patterns, start, end)),
    decreases haystack.len() - start,
{
    if exists|s: int, i: int| leftmost_longest(haystack, patterns, start, s, i) {
        let (s, i) = choose|s: int, i: int| leftmost_longest(haystack, patterns, start, s, i);
        let stop = s + patterns[i].len();
        run_at(haystack, patterns, replacements, start, end, s, i);
        if s < end {
            if stop > end {
                run_renders_pieces(haystack, patterns, replacements, s + 1, stop);
                render_joins(haystack, replacements, seq![Piece::Mark(i)], pieces(haystack, patterns, s + 1, stop));
                render_one(haystack, replacements, Piece::Mark(i));
            } else {
                run_renders_pieces(haystack, patterns, replacements, s + 1, end);
            }
        } else {
            run_renders_pieces(haystack, patterns, replacements, s + 1, stop);
            let marks = seq![Piece::Raw(end, s), Piece::Mark(i)];
            render_joins(haystack, replacements, marks, pieces(haystack, patterns, s + 1, stop));
            assert(marks =~= seq![Piece::Raw(end, s)] + seq![Piece::Mark(i)]);
            render_joins(haystack, replacements, seq![Piece::Raw(end, s)], seq![Piece::Mark(i)]);
            render_one(haystack, replacements, Piece::Raw(end, s));
            render_one(haystack, replacements, Piece::Mark(i));
        }
    } else {
        render_one(haystack, replacements, Piece::Raw(end, haystack.len() as int));
    }
}

proof fn raw_pieces_miss_every_occurrence(haystack: Seq<u8>, patterns: Seq<Seq<u8>>, start: int, end: int)
    requires
        0 <= start <= end <= haystack.len(),
        nonempty(patterns),
        covered_up_to(haystack, patterns, start, end),
    ensures
        forall|piece: int, at: int, index: int|
            0 <= piece < pieces(haystack, patterns, start, end).len() && 0 <= index < patterns.len()
                && #[trigger] occurs(haystack, at, patterns[index])
                ==> misses(#[trigger] pieces(haystack, patterns, start, end)[piece], at, patterns[index].len() as int),
    decreases haystack.len() - start,
{
    let parts = pieces(haystack, patterns, start, end);
    if exists|s: int, i: int| leftmost_longest(haystack, patterns, start, s, i) {
        let (s, i) = choose|s: int, i: int| leftmost_longest(haystack, patterns, start, s, i);
        let stop = s + patterns[i].len();
        run_at(haystack, patterns, Seq::empty(), start, end, s, i);
        let next = if s < end && stop <= end { end } else { stop };
        assert forall|at: int, index: int|
            at < s + 1 && 0 <= index < patterns.len() && #[trigger] occurs(haystack, at, patterns[index])
            implies at + patterns[index].len() <= next by {
            if at >= start && at < s {
                assert(!occurs(haystack, at, patterns[index]));
            }
        }
        raw_pieces_miss_every_occurrence(haystack, patterns, s + 1, next);
        let later = pieces(haystack, patterns, s + 1, next);
        if s >= end {
            assert forall|at: int, index: int|
                0 <= index < patterns.len() && #[trigger] occurs(haystack, at, patterns[index])
                implies misses(Piece::Raw(end, s), at, patterns[index].len() as int) by {
                if at >= start && at < s {
                    assert(!occurs(haystack, at, patterns[index]));
                }
            }
            assert forall|piece: int| 2 <= piece < parts.len() implies #[trigger] parts[piece] == later[piece - 2] by {}
        } else if stop > end {
            assert forall|piece: int| 1 <= piece < parts.len() implies #[trigger] parts[piece] == later[piece - 1] by {}
        }
    } else {
        assert forall|at: int, index: int|
            0 <= index < patterns.len() && #[trigger] occurs(haystack, at, patterns[index])
            implies misses(Piece::Raw(end, haystack.len() as int), at, patterns[index].len() as int) by {
            if at >= start {
                let _ = first_occurrence(haystack, patterns, start, at, index);
            }
        }
    }
}

pub(crate) proof fn a_scrub_releases_no_byte_of_any_secret(haystack: Seq<u8>, patterns: Seq<Seq<u8>>, replacements: Seq<Seq<u8>>)
    requires
        nonempty(patterns),
    ensures
        scrub(haystack, patterns, replacements) == render(haystack, replacements, pieces(haystack, patterns, 0, 0)),
        forall|piece: int, at: int, index: int|
            0 <= piece < pieces(haystack, patterns, 0, 0).len() && 0 <= index < patterns.len()
                && #[trigger] occurs(haystack, at, patterns[index])
                ==> misses(#[trigger] pieces(haystack, patterns, 0, 0)[piece], at, patterns[index].len() as int),
{
    run_renders_pieces(haystack, patterns, replacements, 0, 0);
    raw_pieces_miss_every_occurrence(haystack, patterns, 0, 0);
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
        nonempty(pats(matcher)) && replacements.len() == pats(matcher).len() ==> match r {
            Some((out, open)) => forall|rest: Seq<u8>|
                settled(input@, rest, pats(matcher), boundary as int)
                    ==> #[trigger] run(input@ + rest, pats(matcher), texts(replacements@), 0, covered as int) == out@ + run(
                    input@ + rest,
                    pats(matcher),
                    texts(replacements@),
                    boundary as int,
                    boundary + open,
                ),
            None => forall|rest: Seq<u8>|
                settled(input@, rest, pats(matcher), boundary as int)
                    ==> #[trigger] run(input@ + rest, pats(matcher), texts(replacements@), 0, covered as int).len() > limit,
        },
{
    let ghost ps = pats(matcher);
    let ghost reps = texts(replacements@);
    let ghost ready = nonempty(ps) && replacements.len() == ps.len();
    let ghost mut scanned: int = 0;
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
                ps == patterns(*searcher),
                ps == pats(matcher),
                scanned == start,
                ready == (nonempty(ps) && replacements.len() == ps.len()),
                reps == texts(replacements@),
                found matches Some((at, stop, index)) ==> start <= at <= stop <= input.len() && index < ps.len(),
                ready ==> reports(input@, ps, start as int, found),
                ready ==> forall|rest: Seq<u8>|
                    settled(input@, rest, ps, boundary as int) ==> #[trigger] run(input@ + rest, ps, reps, 0, covered as int)
                        == out@ + run(input@ + rest, ps, reps, start as int, end as int),
            decreases input.len() - start,
        {
            let (at, stop, index) = found.unwrap();
            if stop <= at || index >= replacements.len() {
                proof {
                    if ready {
                        assert(ps[index as int].len() > 0);
                    }
                }
                return None;
            }
            let ghost before = out@;
            proof {
                if ready {
                    assert forall|rest: Seq<u8>| settled(input@, rest, ps, boundary as int) implies #[trigger] run(
                        input@ + rest,
                        ps,
                        reps,
                        start as int,
                        end as int,
                    ) == if at < end {
                        if stop > end {
                            reps[index as int] + run(input@ + rest, ps, reps, at + 1, stop as int)
                        } else {
                            run(input@ + rest, ps, reps, at + 1, end as int)
                        }
                    } else {
                        input@.subrange(end as int, at as int) + reps[index as int] + run(input@ + rest, ps, reps, at + 1, stop as int)
                    } by {
                        let whole = input@ + rest;
                        lift(input@, rest, ps, start as int, at as int, index as int, boundary as int);
                        run_at(whole, ps, reps, start as int, end as int, at as int, index as int);
                        if at >= end {
                            assert(whole.subrange(end as int, at as int) =~= input@.subrange(end as int, at as int));
                        }
                    }
                }
            }
            let replacement = replacements[index];
            if at < end {
                if stop > end {
                    if !append(&mut out, replacement, limit) {
                        proof {
                            if ready {
                                assert forall|rest: Seq<u8>| settled(input@, rest, ps, boundary as int) implies #[trigger] run(
                                    input@ + rest,
                                    ps,
                                    reps,
                                    0,
                                    covered as int,
                                ).len() > limit by {
                                    assert(reps[index as int] == replacement@);
                                }
                            }
                        }
                        return None;
                    }
                    proof {
                        if ready {
                            assert forall|rest: Seq<u8>| settled(input@, rest, ps, boundary as int) implies #[trigger] run(
                                input@ + rest,
                                ps,
                                reps,
                                0,
                                covered as int,
                            ) == out@ + run(input@ + rest, ps, reps, at + 1, stop as int) by {
                                assert(reps[index as int] == replacement@);
                                let tail = run(input@ + rest, ps, reps, at + 1, stop as int);
                                assert(before + (reps[index as int] + tail) =~= out@ + tail);
                            }
                        }
                    }
                    end = stop;
                }
            } else {
                if !append(&mut out, &input[end..at], limit) {
                    proof {
                        if ready {
                            assert forall|rest: Seq<u8>| settled(input@, rest, ps, boundary as int) implies #[trigger] run(
                                input@ + rest,
                                ps,
                                reps,
                                0,
                                covered as int,
                            ).len() > limit by {}
                        }
                    }
                    return None;
                }
                if !append(&mut out, replacement, limit) {
                    proof {
                        if ready {
                            assert forall|rest: Seq<u8>| settled(input@, rest, ps, boundary as int) implies #[trigger] run(
                                input@ + rest,
                                ps,
                                reps,
                                0,
                                covered as int,
                            ).len() > limit by {
                                assert(reps[index as int] == replacement@);
                            }
                        }
                    }
                    return None;
                }
                proof {
                    if ready {
                        assert forall|rest: Seq<u8>| settled(input@, rest, ps, boundary as int) implies #[trigger] run(
                            input@ + rest,
                            ps,
                            reps,
                            0,
                            covered as int,
                        ) == out@ + run(input@ + rest, ps, reps, at + 1, stop as int) by {
                            assert(reps[index as int] == replacement@);
                            let tail = run(input@ + rest, ps, reps, at + 1, stop as int);
                            assert(before + (input@.subrange(end as int, at as int) + reps[index as int] + tail)
                                =~= out@ + tail);
                        }
                    }
                }
                end = stop;
            }
            start = at + 1;
            proof {
                scanned = start as int;
            }
            found = find(searcher, input, start);
        }
        proof {
            if ready {
                assert forall|at: int, other: int| start <= at < boundary && 0 <= other < ps.len()
                    implies !#[trigger] occurs(input@, at, ps[other]) by {
                    if let Some((first, stop, index)) = found {
                        assert(at < first);
                    }
                }
            }
        };
    }
    proof {
        if ready && matcher is None {
            assert forall|rest: Seq<u8>| settled(input@, rest, ps, boundary as int) implies #[trigger] run(
                input@ + rest,
                ps,
                reps,
                0,
                covered as int,
            ) == out@ + run(input@ + rest, ps, reps, scanned, end as int) by {
                assert(out@ + run(input@ + rest, ps, reps, 0, covered as int) =~= run(input@ + rest, ps, reps, 0, covered as int));
            }
        }
    }
    proof {
        if ready {
            assert(scanned <= end && scanned <= boundary);
            assert forall|at: int, other: int| scanned <= at < boundary && 0 <= other < ps.len()
                implies !#[trigger] occurs(input@, at, ps[other]) by {}
            assert forall|rest: Seq<u8>| settled(input@, rest, ps, boundary as int) implies #[trigger] run(
                input@ + rest,
                ps,
                reps,
                0,
                covered as int,
            ) == out@ + run(input@ + rest, ps, reps, scanned, end as int) by {}
        }
    }
    let ghost before = out@;
    let ghost stopped = end;
    if end < boundary {
        if !append(&mut out, &input[end..boundary], limit) {
            proof {
                if ready {
                    assert forall|rest: Seq<u8>| settled(input@, rest, ps, boundary as int) implies #[trigger] run(
                        input@ + rest,
                        ps,
                        reps,
                        0,
                        covered as int,
                    ).len() > limit by {
                        let whole = input@ + rest;
                        lift_gap(input@, rest, ps, scanned, boundary as int);
                        run_skips(whole, ps, reps, scanned, stopped as int, boundary as int);
                        assert(whole.subrange(stopped as int, boundary as int) =~= input@.subrange(
                            stopped as int,
                            boundary as int,
                        ));
                    }
                }
            }
            return None;
        }
        end = boundary;
    }
    proof {
        if ready {
            assert forall|rest: Seq<u8>| settled(input@, rest, ps, boundary as int) implies #[trigger] run(
                input@ + rest,
                ps,
                reps,
                0,
                covered as int,
            ) == out@ + run(input@ + rest, ps, reps, boundary as int, end as int) by {
                let whole = input@ + rest;
                lift_gap(input@, rest, ps, scanned, boundary as int);
                run_skips(whole, ps, reps, scanned, stopped as int, boundary as int);
                if stopped < boundary {
                    let tail = run(whole, ps, reps, boundary as int, boundary as int);
                    assert(whole.subrange(stopped as int, boundary as int) =~= input@.subrange(
                        stopped as int,
                        boundary as int,
                    ));
                    assert(before + (input@.subrange(stopped as int, boundary as int) + tail) =~= out@ + tail);
                }
            }
        }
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
        streams(matcher, values@, borders@, replacements@) && covered <= input.len() ==> match r {
            Some((out, consumed, open)) => forall|rest: Seq<u8>|
                #[trigger] run(input@ + rest, texts(values@), texts(replacements@), 0, covered as int) == out@ + run(
                    input@.subrange(consumed as int, input.len() as int) + rest,
                    texts(values@),
                    texts(replacements@),
                    0,
                    open as int,
                ),
            None => forall|rest: Seq<u8>|
                #[trigger] run(input@ + rest, texts(values@), texts(replacements@), 0, covered as int).len() > limit,
        },
{
    if covered > input.len() {
        return None;
    }
    let retained = hold(values, borders, input);
    let boundary = input.len() - retained;
    let result = emit(matcher, replacements, input, covered, boundary, limit, 0);
    proof {
        if streams(matcher, values@, borders@, replacements@) {
            let ps = texts(values@);
            let reps = texts(replacements@);
            assert(nonempty(ps)) by {
                assert forall|i: int| 0 <= i < ps.len() implies #[trigger] ps[i].len() > 0 by {
                    assert(failure(ps[i], borders@[i]@));
                }
            }
            assert forall|rest: Seq<u8>| #[trigger] settled(input@, rest, ps, boundary as int) by {
                assert(settled(input@, rest, texts(values@), input.len() - retained));
            }
            if result is Some {
                let out = (result->0).0;
                let open = (result->0).1;
                assert forall|rest: Seq<u8>| #[trigger] run(input@ + rest, ps, reps, 0, covered as int) == out@ + run(
                    input@.subrange(boundary as int, input.len() as int) + rest,
                    ps,
                    reps,
                    0,
                    open as int,
                ) by {
                    let whole = input@ + rest;
                    assert(settled(input@, rest, ps, boundary as int));
                    run_shifted(whole, ps, reps, boundary as int, boundary as int, boundary + open);
                    assert(whole.subrange(boundary as int, whole.len() as int)
                        =~= input@.subrange(boundary as int, input.len() as int) + rest);
                }
            } else {
                assert forall|rest: Seq<u8>| #[trigger] run(input@ + rest, ps, reps, 0, covered as int).len() > limit by {
                    assert(settled(input@, rest, ps, boundary as int));
                }
            }
        }
    }
    let (out, open) = result?;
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
        nonempty(pats(matcher)) && replacements.len() == pats(matcher).len() && covered <= bytes.len() ==> match r {
            Some(out) => out@ == run(bytes@, pats(matcher), texts(replacements@), 0, covered as int),
            None => run(bytes@, pats(matcher), texts(replacements@), 0, covered as int).len() > limit,
        },
{
    if covered > bytes.len() {
        return None;
    }
    let capacity = if bytes.len() < limit { bytes.len() } else { limit };
    let result = emit(matcher, replacements, bytes, covered, bytes.len(), limit, capacity);
    proof {
        let ps = pats(matcher);
        let reps = texts(replacements@);
        if nonempty(ps) && replacements.len() == ps.len() {
            let nothing = Seq::<u8>::empty();
            assert(bytes@ + nothing =~= bytes@);
            assert forall|start: int, index: int|
                start < bytes.len() && 0 <= index < ps.len() && #[trigger] occurs(bytes@ + nothing, start, ps[index])
                implies start + ps[index].len() <= bytes.len() by {}
            assert(settled(bytes@, nothing, ps, bytes.len() as int));
            if result is Some {
                let out = (result->0).0;
                let open = (result->0).1;
                assert(run(bytes@ + nothing, ps, reps, 0, covered as int) == out@ + run(
                    bytes@ + nothing,
                    ps,
                    reps,
                    bytes.len() as int,
                    bytes.len() + open,
                ));
                run_none(bytes@, ps, reps, bytes.len() as int, bytes.len() as int);
                assert(bytes@.subrange(bytes.len() as int, bytes.len() as int) =~= Seq::<u8>::empty());
                assert(out@ + Seq::<u8>::empty() =~= out@);
            } else {
                assert(run(bytes@ + nothing, ps, reps, 0, covered as int).len() > limit);
            }
        }
    }
    let (out, _) = result?;
    Some(out)
}

pub(crate) proof fn a_new_stream_agrees(patterns: Seq<Seq<u8>>, replacements: Seq<Seq<u8>>)
    ensures
        agrees(Seq::empty(), Seq::empty(), 0, Seq::empty(), patterns, replacements),
{
    assert forall|rest: Seq<u8>| Seq::<u8>::empty() + run(Seq::<u8>::empty() + rest, patterns, replacements, 0, 0)
        == #[trigger] scrub(Seq::<u8>::empty() + rest, patterns, replacements) by {
        assert(Seq::<u8>::empty() + run(Seq::<u8>::empty() + rest, patterns, replacements, 0, 0)
            =~= run(Seq::<u8>::empty() + rest, patterns, replacements, 0, 0));
    }
}

pub(crate) proof fn a_push_keeps_the_stream_in_agreement(
    emitted: Seq<u8>,
    pending: Seq<u8>,
    covered: int,
    received: Seq<u8>,
    chunk: Seq<u8>,
    out: Seq<u8>,
    kept: Seq<u8>,
    open: int,
    patterns: Seq<Seq<u8>>,
    replacements: Seq<Seq<u8>>,
)
    requires
        agrees(emitted, pending, covered, received, patterns, replacements),
        forall|rest: Seq<u8>|
            #[trigger] run(pending + chunk + rest, patterns, replacements, 0, covered)
                == out + run(kept + rest, patterns, replacements, 0, open),
    ensures
        agrees(emitted + out, kept, open, received + chunk, patterns, replacements),
{
    assert forall|rest: Seq<u8>| (emitted + out) + run(kept + rest, patterns, replacements, 0, open)
        == #[trigger] scrub(received + chunk + rest, patterns, replacements) by {
        assert(pending + (chunk + rest) =~= pending + chunk + rest);
        assert(received + (chunk + rest) =~= received + chunk + rest);
        assert(emitted + run(pending + (chunk + rest), patterns, replacements, 0, covered)
            == scrub(received + (chunk + rest), patterns, replacements));
        assert(run(pending + chunk + rest, patterns, replacements, 0, covered)
            == out + run(kept + rest, patterns, replacements, 0, open));
        assert((emitted + out) + run(kept + rest, patterns, replacements, 0, open)
            =~= emitted + (out + run(kept + rest, patterns, replacements, 0, open)));
    }
}

pub(crate) proof fn a_finished_stream_equals_the_one_shot_scrub(
    emitted: Seq<u8>,
    pending: Seq<u8>,
    covered: int,
    received: Seq<u8>,
    patterns: Seq<Seq<u8>>,
    replacements: Seq<Seq<u8>>,
)
    requires
        agrees(emitted, pending, covered, received, patterns, replacements),
    ensures
        emitted + run(pending, patterns, replacements, 0, covered) == scrub(received, patterns, replacements),
{
    let nothing = Seq::<u8>::empty();
    assert(pending + nothing =~= pending);
    assert(received + nothing =~= received);
    assert(emitted + run(pending + nothing, patterns, replacements, 0, covered)
        == scrub(received + nothing, patterns, replacements));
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
