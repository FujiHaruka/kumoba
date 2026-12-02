use std::net::IpAddr;
use vstd::prelude::*;

verus! {

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Address {
    V4(u32),
    V6(u128),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    Never,
    Public,
    Private,
}

pub(crate) open spec fn v4(a: int, b: int, c: int, d: int) -> int {
    a * 0x100_0000 + b * 0x1_0000 + c * 0x100 + d
}

pub(crate) open spec fn v6(a: int, b: int, c: int, d: int, e: int, f: int, g: int, h: int) -> int {
    a * 0x1_0000_0000_0000_0000_0000_0000_0000 + b * 0x1_0000_0000_0000_0000_0000_0000
        + c * 0x1_0000_0000_0000_0000_0000 + d * 0x1_0000_0000_0000_0000 + e * 0x1_0000_0000_0000
        + f * 0x1_0000_0000 + g * 0x1_0000 + h
}

pub(crate) open spec fn within(ip: int, first: int, last: int) -> bool {
    first <= ip <= last
}

pub(crate) open spec fn always_blocked_v4(ip: u32) -> bool {
    within(ip as int, v4(0, 0, 0, 0), v4(0, 255, 255, 255))
        || within(ip as int, v4(127, 0, 0, 0), v4(127, 255, 255, 255))
        || within(ip as int, v4(169, 254, 0, 0), v4(169, 254, 255, 255))
        || ip == v4(168, 63, 129, 16)
        || ip == v4(100, 100, 100, 200)
        || within(ip as int, v4(192, 0, 0, 0), v4(192, 0, 0, 255))
        || within(ip as int, v4(224, 0, 0, 0), v4(255, 255, 255, 255))
}

pub(crate) open spec fn always_blocked_v6(ip: u128) -> bool {
    within(ip as int, v6(0, 0, 0, 0, 0, 0, 0, 0), v6(0, 0, 0, 0, 0, 0, 0xffff, 0xffff))
        || within(ip as int, v6(0, 0, 0, 0, 0, 0xffff, 0, 0), v6(0, 0, 0, 0, 0, 0xffff, 0xffff, 0xffff))
        || within(ip as int, v6(0, 0, 0, 0, 0xffff, 0, 0, 0), v6(0, 0, 0, 0, 0xffff, 0, 0xffff, 0xffff))
        || within(ip as int, v6(0x64, 0xff9b, 0, 0, 0, 0, 0, 0), v6(0x64, 0xff9b, 0, 0, 0, 0, 0xffff, 0xffff))
        || within(ip as int, v6(0x64, 0xff9b, 1, 0, 0, 0, 0, 0), v6(0x64, 0xff9b, 1, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff))
        || within(ip as int, v6(0x2001, 0, 0, 0, 0, 0, 0, 0), v6(0x2001, 0, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff))
        || within(ip as int, v6(0x2002, 0, 0, 0, 0, 0, 0, 0), v6(0x2002, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff))
        || within(ip as int, v6(0xfe80, 0, 0, 0, 0, 0, 0, 0), v6(0xfebf, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff))
        || within(ip as int, v6(0xfec0, 0, 0, 0, 0, 0, 0, 0), v6(0xfeff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff))
        || within(ip as int, v6(0xff00, 0, 0, 0, 0, 0, 0, 0), v6(0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff))
        || within(ip as int, v6(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0), v6(0xfd00, 0x0ec2, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff))
        || ip == v6(0xfd20, 0x00ce, 0, 0, 0, 0, 0, 0x0254)
}

pub(crate) open spec fn non_public_v4(ip: u32) -> bool {
    within(ip as int, v4(0, 0, 0, 0), v4(0, 255, 255, 255))
        || within(ip as int, v4(10, 0, 0, 0), v4(10, 255, 255, 255))
        || within(ip as int, v4(100, 64, 0, 0), v4(100, 127, 255, 255))
        || within(ip as int, v4(127, 0, 0, 0), v4(127, 255, 255, 255))
        || within(ip as int, v4(169, 254, 0, 0), v4(169, 254, 255, 255))
        || within(ip as int, v4(172, 16, 0, 0), v4(172, 31, 255, 255))
        || within(ip as int, v4(192, 0, 0, 0), v4(192, 0, 0, 255))
        || within(ip as int, v4(192, 0, 2, 0), v4(192, 0, 2, 255))
        || within(ip as int, v4(192, 31, 196, 0), v4(192, 31, 196, 255))
        || within(ip as int, v4(192, 52, 193, 0), v4(192, 52, 193, 255))
        || within(ip as int, v4(192, 88, 99, 0), v4(192, 88, 99, 255))
        || within(ip as int, v4(192, 168, 0, 0), v4(192, 168, 255, 255))
        || within(ip as int, v4(192, 175, 48, 0), v4(192, 175, 48, 255))
        || within(ip as int, v4(198, 18, 0, 0), v4(198, 19, 255, 255))
        || within(ip as int, v4(198, 51, 100, 0), v4(198, 51, 100, 255))
        || within(ip as int, v4(203, 0, 113, 0), v4(203, 0, 113, 255))
        || within(ip as int, v4(224, 0, 0, 0), v4(255, 255, 255, 255))
}

pub(crate) open spec fn canonical_spec(address: Address) -> Address {
    match address {
        Address::V6(ip) if v6(0, 0, 0, 0, 0, 0xffff, 0, 0) <= ip <= v6(0, 0, 0, 0, 0, 0xffff, 0xffff, 0xffff) =>
            Address::V4((ip - v6(0, 0, 0, 0, 0, 0xffff, 0, 0)) as u32),
        _ => address,
    }
}

pub(crate) open spec fn reach_spec(address: Address) -> Reach {
    match canonical_spec(address) {
        Address::V4(ip) => if always_blocked_v4(ip) {
            Reach::Never
        } else if non_public_v4(ip) {
            Reach::Private
        } else {
            Reach::Public
        },
        Address::V6(ip) => if always_blocked_v6(ip) {
            Reach::Never
        } else {
            Reach::Private
        },
    }
}

pub(crate) open spec fn mapped(ip: u32) -> u128 {
    (v6(0, 0, 0, 0, 0, 0xffff, 0, 0) + ip) as u128
}

pub(crate) proof fn ipv6_spellings_of_an_ipv4_address(ip: u32, low: u128)
    requires
        low < 0x1_0000_0000_0000_0000_0000,
    ensures
        reach_spec(Address::V6(mapped(ip))) == reach_spec(Address::V4(ip)),
        reach_spec(Address::V6(ip as u128)) == Reach::Never,
        reach_spec(Address::V6((v6(0, 0, 0, 0, 0xffff, 0, 0, 0) + ip) as u128)) == Reach::Never,
        reach_spec(Address::V6((v6(0x64, 0xff9b, 0, 0, 0, 0, 0, 0) + ip) as u128)) == Reach::Never,
        reach_spec(Address::V6((v6(0x2002, 0, 0, 0, 0, 0, 0, 0) + ip * 0x1_0000_0000_0000_0000_0000 + low) as u128)) == Reach::Never,
{
}

fn in_prefix_v4(ip: u32, network: u32, prefix: u32) -> (r: bool)
    requires
        1 <= prefix <= 32,
    ensures
        r == (ip & (u32::MAX << (32 - prefix) as u32) == network),
{
    ip & (u32::MAX << (32 - prefix)) == network
}

pub(crate) fn never_allowed_v4(ip: u32) -> (r: bool)
    ensures
        r == always_blocked_v4(ip),
{
    proof {
        assert(
            ((ip & (u32::MAX << 24u32) == 0x0000_0000u32) == (ip <= 0x00ff_ffffu32))
            && ((ip & (u32::MAX << 24u32) == 0x7f00_0000u32) == (0x7f00_0000u32 <= ip && ip <= 0x7fff_ffffu32))
            && ((ip & (u32::MAX << 16u32) == 0xa9fe_0000u32) == (0xa9fe_0000u32 <= ip && ip <= 0xa9fe_ffffu32))
            && ((ip & (u32::MAX << 8u32) == 0xc000_0000u32) == (0xc000_0000u32 <= ip && ip <= 0xc000_00ffu32))
            && ((ip & (u32::MAX << 28u32) == 0xe000_0000u32) == (0xe000_0000u32 <= ip && ip <= 0xefff_ffffu32))
            && ((ip & (u32::MAX << 28u32) == 0xf000_0000u32) == (0xf000_0000u32 <= ip))
            && ((ip & (u32::MAX << 0u32) == 0xa83f_8110u32) == (ip == 0xa83f_8110u32))
            && ((ip & (u32::MAX << 0u32) == 0x6464_64c8u32) == (ip == 0x6464_64c8u32))
        ) by (bit_vector);
    }
    in_prefix_v4(ip, 0x0000_0000, 8)
        || in_prefix_v4(ip, 0x7f00_0000, 8)
        || in_prefix_v4(ip, 0xa9fe_0000, 16)
        || in_prefix_v4(ip, 0xc000_0000, 24)
        || in_prefix_v4(ip, 0xe000_0000, 4)
        || in_prefix_v4(ip, 0xf000_0000, 4)
        || in_prefix_v4(ip, 0xa83f_8110, 32)
        || in_prefix_v4(ip, 0x6464_64c8, 32)
}

fn in_prefix_v6(ip: u128, network: u128, prefix: u32) -> (r: bool)
    requires
        1 <= prefix <= 128,
    ensures
        r == (ip >> (128 - prefix) as u128 == network >> (128 - prefix) as u128),
{
    let shift = 128 - prefix;
    ip >> shift as u128 == network >> shift as u128
}

pub(crate) fn never_allowed_v6(ip: u128) -> (r: bool)
    ensures
        r == always_blocked_v6(ip),
{
    proof {
        assert(
            ((ip >> 32u128 == 0u128 >> 32u128) == (ip <= 0xffff_ffffu128))
            && ((ip >> 32u128 == (0xffffu128 << 32u128) >> 32u128) == (0xffff_0000_0000u128 <= ip && ip <= 0xffff_ffff_ffffu128))
            && ((ip >> 32u128 == (0xffffu128 << 48u128) >> 32u128) == (0xffff_0000_0000_0000u128 <= ip && ip <= 0xffff_0000_ffff_ffffu128))
            && ((ip >> 32u128 == (0x0064_ff9bu128 << 96u128) >> 32u128) == (0x0064_ff9b_0000_0000_0000_0000_0000_0000u128 <= ip && ip <= 0x0064_ff9b_0000_0000_0000_0000_ffff_ffffu128))
            && ((ip >> 80u128 == (0x0064_ff9b_0001u128 << 80u128) >> 80u128) == (0x0064_ff9b_0001_0000_0000_0000_0000_0000u128 <= ip && ip <= 0x0064_ff9b_0001_ffff_ffff_ffff_ffff_ffffu128))
            && ((ip >> 96u128 == (0x2001_0000u128 << 96u128) >> 96u128) == (0x2001_0000_0000_0000_0000_0000_0000_0000u128 <= ip && ip <= 0x2001_0000_ffff_ffff_ffff_ffff_ffff_ffffu128))
            && ((ip >> 112u128 == (0x2002u128 << 112u128) >> 112u128) == (0x2002_0000_0000_0000_0000_0000_0000_0000u128 <= ip && ip <= 0x2002_ffff_ffff_ffff_ffff_ffff_ffff_ffffu128))
            && ((ip >> 118u128 == (0xfe80u128 << 112u128) >> 118u128) == (0xfe80_0000_0000_0000_0000_0000_0000_0000u128 <= ip && ip <= 0xfebf_ffff_ffff_ffff_ffff_ffff_ffff_ffffu128))
            && ((ip >> 118u128 == (0xfec0u128 << 112u128) >> 118u128) == (0xfec0_0000_0000_0000_0000_0000_0000_0000u128 <= ip && ip <= 0xfeff_ffff_ffff_ffff_ffff_ffff_ffff_ffffu128))
            && ((ip >> 120u128 == (0xff00u128 << 112u128) >> 120u128) == (0xff00_0000_0000_0000_0000_0000_0000_0000u128 <= ip))
            && ((ip >> 96u128 == (0xfd00_0ec2u128 << 96u128) >> 96u128) == (0xfd00_0ec2_0000_0000_0000_0000_0000_0000u128 <= ip && ip <= 0xfd00_0ec2_ffff_ffff_ffff_ffff_ffff_ffffu128))
            && ((ip >> 0u128 == 0xfd20_00ce_0000_0000_0000_0000_0000_0254u128 >> 0u128) == (ip == 0xfd20_00ce_0000_0000_0000_0000_0000_0254u128))
        ) by (bit_vector);
    }
    in_prefix_v6(ip, 0, 96)
        || in_prefix_v6(ip, 0xffff << 32, 96)
        || in_prefix_v6(ip, 0xffff << 48, 96)
        || in_prefix_v6(ip, 0x0064_ff9b << 96, 96)
        || in_prefix_v6(ip, 0x0064_ff9b_0001 << 80, 48)
        || in_prefix_v6(ip, 0x2001_0000 << 96, 32)
        || in_prefix_v6(ip, 0x2002 << 112, 16)
        || in_prefix_v6(ip, 0xfe80 << 112, 10)
        || in_prefix_v6(ip, 0xfec0 << 112, 10)
        || in_prefix_v6(ip, 0xff00 << 112, 8)
        || in_prefix_v6(ip, 0xfd00_0ec2 << 96, 32)
        || in_prefix_v6(ip, 0xfd20_00ce_0000_0000_0000_0000_0000_0254, 128)
}

pub(crate) fn public_v4(ip: u32) -> (r: bool)
    ensures
        r == !non_public_v4(ip),
{
    proof {
        assert(
            ((ip & (u32::MAX << 24u32) == 0x0000_0000u32) == (ip <= 0x00ff_ffffu32))
            && ((ip & (u32::MAX << 24u32) == 0x0a00_0000u32) == (0x0a00_0000u32 <= ip && ip <= 0x0aff_ffffu32))
            && ((ip & (u32::MAX << 22u32) == 0x6440_0000u32) == (0x6440_0000u32 <= ip && ip <= 0x647f_ffffu32))
            && ((ip & (u32::MAX << 24u32) == 0x7f00_0000u32) == (0x7f00_0000u32 <= ip && ip <= 0x7fff_ffffu32))
            && ((ip & (u32::MAX << 16u32) == 0xa9fe_0000u32) == (0xa9fe_0000u32 <= ip && ip <= 0xa9fe_ffffu32))
            && ((ip & (u32::MAX << 20u32) == 0xac10_0000u32) == (0xac10_0000u32 <= ip && ip <= 0xac1f_ffffu32))
            && ((ip & (u32::MAX << 8u32) == 0xc000_0000u32) == (0xc000_0000u32 <= ip && ip <= 0xc000_00ffu32))
            && ((ip & (u32::MAX << 8u32) == 0xc000_0200u32) == (0xc000_0200u32 <= ip && ip <= 0xc000_02ffu32))
            && ((ip & (u32::MAX << 8u32) == 0xc01f_c400u32) == (0xc01f_c400u32 <= ip && ip <= 0xc01f_c4ffu32))
            && ((ip & (u32::MAX << 8u32) == 0xc034_c100u32) == (0xc034_c100u32 <= ip && ip <= 0xc034_c1ffu32))
            && ((ip & (u32::MAX << 8u32) == 0xc058_6300u32) == (0xc058_6300u32 <= ip && ip <= 0xc058_63ffu32))
            && ((ip & (u32::MAX << 16u32) == 0xc0a8_0000u32) == (0xc0a8_0000u32 <= ip && ip <= 0xc0a8_ffffu32))
            && ((ip & (u32::MAX << 8u32) == 0xc0af_3000u32) == (0xc0af_3000u32 <= ip && ip <= 0xc0af_30ffu32))
            && ((ip & (u32::MAX << 17u32) == 0xc612_0000u32) == (0xc612_0000u32 <= ip && ip <= 0xc613_ffffu32))
            && ((ip & (u32::MAX << 8u32) == 0xc633_6400u32) == (0xc633_6400u32 <= ip && ip <= 0xc633_64ffu32))
            && ((ip & (u32::MAX << 8u32) == 0xcb00_7100u32) == (0xcb00_7100u32 <= ip && ip <= 0xcb00_71ffu32))
            && ((ip & (u32::MAX << 28u32) == 0xe000_0000u32) == (0xe000_0000u32 <= ip && ip <= 0xefff_ffffu32))
            && ((ip & (u32::MAX << 28u32) == 0xf000_0000u32) == (0xf000_0000u32 <= ip))
        ) by (bit_vector);
    }
    !(in_prefix_v4(ip, 0x0000_0000, 8)
        || in_prefix_v4(ip, 0x0a00_0000, 8)
        || in_prefix_v4(ip, 0x6440_0000, 10)
        || in_prefix_v4(ip, 0x7f00_0000, 8)
        || in_prefix_v4(ip, 0xa9fe_0000, 16)
        || in_prefix_v4(ip, 0xac10_0000, 12)
        || in_prefix_v4(ip, 0xc000_0000, 24)
        || in_prefix_v4(ip, 0xc000_0200, 24)
        || in_prefix_v4(ip, 0xc01f_c400, 24)
        || in_prefix_v4(ip, 0xc034_c100, 24)
        || in_prefix_v4(ip, 0xc058_6300, 24)
        || in_prefix_v4(ip, 0xc0a8_0000, 16)
        || in_prefix_v4(ip, 0xc0af_3000, 24)
        || in_prefix_v4(ip, 0xc612_0000, 15)
        || in_prefix_v4(ip, 0xc633_6400, 24)
        || in_prefix_v4(ip, 0xcb00_7100, 24)
        || in_prefix_v4(ip, 0xe000_0000, 4)
        || in_prefix_v4(ip, 0xf000_0000, 4))
}

pub(crate) fn canonical(address: Address) -> (r: Address)
    ensures
        r == canonical_spec(address),
{
    match address {
        Address::V6(ip) if ip >> 32 == 0xffff => {
            assert((ip >> 32u128 == 0xffffu128) == (0xffff_0000_0000u128 <= ip && ip <= 0xffff_ffff_ffffu128)) by (bit_vector);
            Address::V4(u32::try_from(ip - 0xffff_0000_0000).unwrap())
        },
        _ => {
            proof {
                if let Address::V6(ip) = address {
                    assert((ip >> 32u128 == 0xffffu128) == (0xffff_0000_0000u128 <= ip && ip <= 0xffff_ffff_ffffu128)) by (bit_vector);
                }
            }
            address
        },
    }
}

pub(crate) fn reach(address: Address) -> (r: Reach)
    ensures
        r == reach_spec(address),
{
    match canonical(address) {
        Address::V4(ip) => if never_allowed_v4(ip) {
            Reach::Never
        } else if public_v4(ip) {
            Reach::Public
        } else {
            Reach::Private
        },
        Address::V6(ip) => if never_allowed_v6(ip) {
            Reach::Never
        } else {
            Reach::Private
        },
    }
}

}

impl From<IpAddr> for Address {
    fn from(ip: IpAddr) -> Self {
        match ip {
            IpAddr::V4(v4) => Self::V4(u32::from(v4)),
            IpAddr::V6(v6) => Self::V6(u128::from(v6)),
        }
    }
}

impl From<Address> for IpAddr {
    fn from(address: Address) -> Self {
        match address {
            Address::V4(bits) => Self::V4(bits.into()),
            Address::V6(bits) => Self::V6(bits.into()),
        }
    }
}
