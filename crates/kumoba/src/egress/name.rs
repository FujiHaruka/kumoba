use vstd::prelude::*;

verus! {

pub(crate) open spec fn subdomain_of(host: Seq<u8>, domain: Seq<u8>) -> bool {
    exists|label: Seq<u8>| label.len() > 0 && host == #[trigger] (label + seq![b'.'] + domain)
}

pub(crate) proof fn a_wildcard_never_matches_its_apex_or_a_look_alike(domain: Seq<u8>, label: Seq<u8>)
    requires
        label.len() > 0,
        label.last() != b'.',
    ensures
        !subdomain_of(domain, domain),
        !subdomain_of(label + domain, domain),
        subdomain_of(label + seq![b'.'] + domain, domain),
{
    if subdomain_of(domain, domain) {
        let other = choose|other: Seq<u8>| other.len() > 0 && domain == #[trigger] (other + seq![b'.'] + domain);
        assert((other + seq![b'.'] + domain).len() == other.len() + 1 + domain.len());
    }
    if subdomain_of(label + domain, domain) {
        let other = choose|other: Seq<u8>| other.len() > 0 && label + domain == #[trigger] (other + seq![b'.'] + domain);
        let at = label.len() - 1;
        assert((label + domain).len() == (other + seq![b'.'] + domain).len());
        assert(at == other.len());
        assert((label + domain)[at] == label.last());
        assert((other + seq![b'.'] + domain)[at] == b'.');
    }
}

fn ends_with(host: &[u8], domain: &[u8]) -> (r: bool)
    ensures
        r == (domain@.len() <= host@.len() && host@.subrange(host@.len() - domain@.len(), host@.len() as int) == domain@),
{
    let end = host.len();
    if domain.len() > end {
        return false;
    }
    let base = end - domain.len();
    let mut i = 0;
    while i < domain.len()
        invariant
            i <= domain@.len(),
            end == host@.len(),
            base == end - domain@.len(),
            forall|j: int| 0 <= j < i ==> host@[base + j] == domain@[j],
        decreases domain@.len() - i,
    {
        if host[base + i] != domain[i] {
            assert(host@.subrange(base as int, host@.len() as int)[i as int] != domain@[i as int]);
            return false;
        }
        i += 1;
    }
    assert(host@.subrange(base as int, host@.len() as int) =~= domain@);
    true
}

proof fn subdomain_by_its_last_bytes(host: Seq<u8>, domain: Seq<u8>)
    ensures
        subdomain_of(host, domain) == (host.len() >= domain.len() + 2
            && host.subrange(host.len() - domain.len(), host.len() as int) == domain
            && host[host.len() - domain.len() - 1] == b'.'),
{
    let base = host.len() - domain.len();
    if subdomain_of(host, domain) {
        let label = choose|label: Seq<u8>| label.len() > 0 && host == #[trigger] (label + seq![b'.'] + domain);
        assert(host.subrange(base, host.len() as int) =~= domain);
        assert(host[base - 1] == (label + seq![b'.'] + domain)[base - 1]);
    } else if host.len() >= domain.len() + 2 && host.subrange(base, host.len() as int) == domain && host[base - 1] == b'.' {
        let label = host.subrange(0, base - 1);
        assert(host =~= label + seq![b'.'] + domain);
    }
}

pub(crate) fn below(domain: &[u8], host: &[u8]) -> (r: bool)
    ensures
        r == subdomain_of(host@, domain@),
{
    proof {
        subdomain_by_its_last_bytes(host@, domain@);
    }
    host.len() > domain.len() && host.len() - domain.len() >= 2 && ends_with(host, domain)
        && host[host.len() - domain.len() - 1] == b'.'
}

pub(crate) fn at_or_below(domain: &[u8], host: &[u8]) -> (r: bool)
    ensures
        r == (host@ == domain@ || subdomain_of(host@, domain@)),
{
    proof {
        if host@.len() == domain@.len() {
            assert(host@.subrange(0, host@.len() as int) =~= host@);
        }
    }
    (host.len() == domain.len() && ends_with(host, domain)) || below(domain, host)
}

}
