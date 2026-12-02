use super::address::{Address, canonical};
#[cfg(verus_keep_ghost)]
use super::address::{canonical_spec, ipv4_mapped_by_its_top_bits, mapped};
use vstd::prelude::*;
#[cfg(verus_keep_ghost)]
use vstd::{
    arithmetic::div_mod::*,
    arithmetic::mul::{lemma_mul_basics, lemma_mul_is_commutative},
    arithmetic::power2::*,
    bits::*,
};

verus! {

pub(crate) open spec fn width(address: Address) -> nat {
    match address {
        Address::V4(_) => 32,
        Address::V6(_) => 128,
    }
}

pub(crate) open spec fn value(address: Address) -> nat {
    match address {
        Address::V4(ip) => ip as nat,
        Address::V6(ip) => ip as nat,
    }
}

pub(crate) open spec fn first(bits: nat, host: nat) -> nat {
    bits / pow2(host) * pow2(host)
}

pub(crate) open spec fn in_range(network: Address, prefix: nat, ip: Address) -> bool {
    width(network) == width(ip) && prefix <= width(network) && {
        let host = (width(network) - prefix) as nat;
        let start = first(value(network), host);
        start <= value(ip) < start + pow2(host)
    }
}

pub(crate) open spec fn covers_spec(network: Address, prefix: nat, ip: Address) -> bool {
    in_range(network, prefix, canonical_spec(ip))
}

pub(crate) open spec fn is_mapped(address: Address) -> bool {
    canonical_spec(address) != address
}

pub(crate) open spec fn written(address: Address, prefix: nat) -> (Address, nat) {
    if is_mapped(address) && prefix >= 96 {
        (canonical_spec(address), (prefix - 96) as nat)
    } else {
        (address, prefix)
    }
}

proof fn same_high_bits_is_in_range(ip: nat, network: nat, host: nat)
    ensures
        (ip / pow2(host) == network / pow2(host)) == (first(network, host) <= ip < first(network, host) + pow2(host)),
{
    let size = pow2(host) as int;
    lemma_pow2_pos(host);
    lemma_fundamental_div_mod(ip as int, size);
    lemma_fundamental_div_mod(network as int, size);
    lemma_mod_bound(ip as int, size);
    if ip / pow2(host) != network / pow2(host) && first(network, host) <= ip < first(network, host) + pow2(host) {
        let high = network as int / size;
        lemma_fundamental_div_mod_converse(ip as int, size, high, ip - high * size);
    }
}

proof fn pow2_128()
    ensures
        pow2(128) == 0x1_0000_0000_0000_0000_0000_0000_0000_0000,
{
    lemma2_to64();
    lemma2_to64_rest();
    lemma_pow2_adds(64, 64);
}

pub(crate) proof fn a_range_is_named_by_any_address_in_it(network: Address, start: Address, prefix: nat, ip: Address)
    requires
        width(start) == width(network),
        prefix <= width(network),
        value(start) == first(value(network), (width(network) - prefix) as nat),
    ensures
        in_range(start, prefix, ip) == in_range(network, prefix, ip),
{
    let host = (width(network) - prefix) as nat;
    same_high_bits_is_in_range(value(ip), value(network), host);
    same_high_bits_is_in_range(value(ip), value(start), host);
    lemma_pow2_pos(host);
    lemma_div_multiples_vanish(value(network) as int / pow2(host) as int, pow2(host) as int);
    lemma_mul_is_commutative(value(network) as int / pow2(host) as int, pow2(host) as int);
}

proof fn mapped_addresses_keep_their_ipv4_order(network: u32, prefix: nat, ip: u32)
    requires
        96 <= prefix <= 128,
    ensures
        in_range(Address::V6(mapped(network)), prefix, Address::V6(mapped(ip)))
            == in_range(Address::V4(network), (prefix - 96) as nat, Address::V4(ip)),
{
    let host = (128 - prefix) as nat;
    let wide = mapped(network);
    let narrow = mapped(ip);
    let shift = host as u128;
    let low = network as u128;
    let x = ip as u128;
    same_high_bits_is_in_range(narrow as nat, wide as nat, host);
    same_high_bits_is_in_range(ip as nat, network as nat, host);
    lemma_u128_shr_is_div(wide, shift);
    lemma_u128_shr_is_div(narrow, shift);
    lemma_u128_shr_is_div(low, shift);
    lemma_u128_shr_is_div(x, shift);
    assert(wide == add(0xffff_0000_0000u128, low) && narrow == add(0xffff_0000_0000u128, x));
    assert((add(0xffff_0000_0000u128, x) >> shift == add(0xffff_0000_0000u128, low) >> shift) == (x >> shift == low >> shift)) by (bit_vector)
        requires
            x <= 0xffff_ffff,
            low <= 0xffff_ffff,
            shift <= 32,
    ;
}

pub(crate) open spec fn as_ipv6(address: Address) -> Address {
    match address {
        Address::V4(ip) => Address::V6(mapped(ip)),
        Address::V6(_) => address,
    }
}

pub(crate) proof fn an_ipv4_mapped_range_covers_what_it_names_in_ipv6(network: u128, prefix: nat, ip: Address)
    requires
        is_mapped(Address::V6(network)),
        96 <= prefix <= 128,
    ensures
        ({
            let (named, length) = written(Address::V6(network), prefix);
            covers_spec(named, length, ip) == in_range(Address::V6(network), prefix, as_ipv6(ip))
        }),
{
    let low = (network - 0xffff_0000_0000) as u32;
    assert(network == mapped(low));
    match ip {
        Address::V4(x) => mapped_addresses_keep_their_ipv4_order(low, prefix, x),
        Address::V6(y) => {
            if is_mapped(ip) {
                let x = (y - 0xffff_0000_0000) as u32;
                assert(y == mapped(x));
                mapped_addresses_keep_their_ipv4_order(low, prefix, x);
            } else {
                let host = (128 - prefix) as nat;
                let shift = host as u128;
                same_high_bits_is_in_range(y as nat, network as nat, host);
                lemma_u128_shr_is_div(y, shift);
                lemma_u128_shr_is_div(network, shift);
                assert(y >> shift != network >> shift) by (bit_vector)
                    requires
                        shift <= 32,
                        0xffff_0000_0000u128 <= network <= 0xffff_ffff_ffffu128,
                        !(0xffff_0000_0000u128 <= y <= 0xffff_ffff_ffffu128),
                ;
            }
        },
    }
}

fn bits(address: Address) -> (r: (u128, u32))
    ensures
        r.0 == value(address),
        r.1 == width(address),
{
    match address {
        Address::V4(ip) => (ip as u128, 32),
        Address::V6(ip) => (ip, 128),
    }
}

fn high_bits(bits: u128, host: u32) -> (r: u128)
    requires
        host <= 128,
    ensures
        r == bits as nat / pow2(host as nat),
{
    if host == 128 {
        proof {
            pow2_128();
            lemma_basic_div(bits as int, pow2(128) as int);
        }
        0
    } else {
        proof {
            lemma_u128_shr_is_div(bits, host as u128);
        }
        bits >> host
    }
}

fn first_bits(bits: u128, host: u32) -> (r: u128)
    requires
        host <= 128,
    ensures
        r == first(bits as nat, host as nat),
        r <= bits,
{
    let high = high_bits(bits, host);
    proof {
        lemma_pow2_pos(host as nat);
        lemma_fundamental_div_mod(bits as int, pow2(host as nat) as int);
        lemma_mod_bound(bits as int, pow2(host as nat) as int);
        lemma_mul_is_commutative(high as int, pow2(host as nat) as int);
    }
    if host == 128 {
        proof {
            pow2_128();
            lemma_basic_div(bits as int, pow2(128) as int);
            lemma_mul_basics(pow2(128) as int);
        }
        0
    } else {
        proof {
            lemma_u128_shl_is_mul(high, host as u128);
        }
        high << host
    }
}

pub(crate) fn masked(address: Address, prefix: u8) -> (r: Result<(Address, Address, u8), u32>)
    ensures
        ({
            let (address, prefix) = written(address, prefix as nat);
            match r {
                Ok((start, named, length)) => named == address && length == prefix && prefix <= width(address)
                    && width(start) == width(address)
                    && value(start) == first(value(address), (width(address) - prefix) as nat),
                Err(limit) => limit == width(address) && prefix > limit,
            }
        }),
{
    proof {
        if let Address::V6(ip) = address {
            ipv4_mapped_by_its_top_bits(ip);
        }
    }
    let (address, prefix) = match address {
        Address::V6(ip) if prefix >= 96 && ip >> 32 == 0xffff => (canonical(address), prefix - 96),
        _ => (address, prefix),
    };
    let (bits, width) = bits(address);
    if prefix as u32 > width {
        return Err(width);
    }
    let start = first_bits(bits, width - prefix as u32);
    let start = match address {
        Address::V4(_) => Address::V4(u32::try_from(start).unwrap()),
        Address::V6(_) => Address::V6(start),
    };
    Ok((start, address, prefix))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Malformed {
    TooLong { limit: u32 },
    HostBits { address: Address, prefix: u8 },
}

pub(crate) fn exact(address: Address, prefix: u8) -> (r: Result<(Address, u8), Malformed>)
    ensures
        ({
            let (address, prefix) = written(address, prefix as nat);
            let host = (width(address) - prefix) as nat;
            match r {
                Ok((named, length)) => named == address && length == prefix && prefix <= width(address)
                    && value(address) == first(value(address), host),
                Err(Malformed::TooLong { limit }) => limit == width(address) && prefix > limit,
                Err(Malformed::HostBits { address: named, prefix: length }) => named == address && length == prefix
                    && prefix <= width(address) && value(address) != first(value(address), host),
            }
        }),
{
    let (start, named, length) = match masked(address, prefix) {
        Ok(range) => range,
        Err(limit) => return Err(Malformed::TooLong { limit }),
    };
    let (start_bits, _) = bits(start);
    let (named_bits, _) = bits(named);
    if start_bits == named_bits {
        Ok((named, length))
    } else {
        Err(Malformed::HostBits { address: named, prefix: length })
    }
}

pub(crate) fn contains(network: Address, prefix: u8, ip: Address) -> (r: bool)
    ensures
        r == covers_spec(network, prefix as nat, ip),
{
    let (network, width) = bits(network);
    let (ip, ip_width) = bits(canonical(ip));
    if width != ip_width || prefix as u32 > width {
        return false;
    }
    let host = width - prefix as u32;
    proof {
        same_high_bits_is_in_range(ip as nat, network as nat, host as nat);
    }
    high_bits(network, host) == high_bits(ip, host)
}

}
