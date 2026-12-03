use serde::Serialize;
use std::{ffi::OsString, ops::RangeInclusive, path::Path};
use vstd::prelude::*;

const DEFAULT_MAX_RUNNING: usize = 4;
const DEFAULT_RESERVED_MIB: u64 = 2048;
const DEFAULT_MIN_FREE_DISK_MIB: u64 = 1024;
const _: () = assert!(MAX_RUNNING_LIMIT == kumoba::MAX_RUNNING_LIMIT);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(
    tag = "mode",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Source {
    Fixed,
    Auto {
        host_memory_mib: u64,
        memory_from: CountedFrom,
        reserved_mib: u64,
        sandbox_mib: u64,
        host_cpus: u64,
        cpus_from: CountedFrom,
        sandbox_cpus: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CountedFrom {
    Host,
    Cgroup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostMemory {
    pub mib: u64,
    pub from: CountedFrom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostCpus {
    pub count: u64,
    pub from: CountedFrom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryBudget {
    pub budget_mib: u64,
    pub host_memory_mib: u64,
    pub memory_from: CountedFrom,
    pub reserved_mib: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaxRunning {
    pub value: usize,
    pub source: Source,
}

fn setting(
    lookup: &impl Fn(&str) -> Option<OsString>,
    name: &str,
) -> Result<Option<String>, String> {
    match lookup(name) {
        None => Ok(None),
        Some(value) => {
            let value = value
                .into_string()
                .map_err(|_| format!("{name} must be text"))?;
            let value = value.trim();
            Ok((!value.is_empty()).then(|| value.to_string()))
        }
    }
}

fn mib(
    lookup: &impl Fn(&str) -> Option<OsString>,
    name: &str,
    default: u64,
    allowed: RangeInclusive<u64>,
) -> Result<u64, String> {
    let Some(value) = setting(lookup, name)? else {
        return Ok(default);
    };
    value
        .parse::<u64>()
        .ok()
        .filter(|mib| allowed.contains(mib))
        .ok_or_else(|| match *allowed.end() {
            u64::MAX => format!("{name} must be a whole number of MiB, not {value}"),
            end => format!(
                "{name} must be a whole number of MiB from {} to {end}, not {value}",
                allowed.start()
            ),
        })
}

pub fn short_of_cpus_for_one_sandbox(source: &Source) -> bool {
    match source {
        Source::Fixed => false,
        Source::Auto {
            host_cpus,
            sandbox_cpus,
            ..
        } => host_cpus < sandbox_cpus,
    }
}

pub fn short_of_one_sandbox(source: &Source) -> bool {
    match source {
        Source::Fixed => false,
        Source::Auto {
            host_memory_mib,
            reserved_mib,
            sandbox_mib,
            ..
        } => host_memory_mib.saturating_sub(*reserved_mib) < *sandbox_mib,
    }
}

fn reserved_mib(lookup: &impl Fn(&str) -> Option<OsString>) -> Result<u64, String> {
    mib(
        lookup,
        "KUMOBAD_RESERVED_MEMORY_MIB",
        DEFAULT_RESERVED_MIB,
        0..=u64::MAX,
    )
}

fn sandbox_cpus(lookup: &impl Fn(&str) -> Option<OsString>) -> Result<u64, String> {
    let name = "KUMOBAD_SANDBOX_CPUS";
    let Some(value) = setting(lookup, name)? else {
        return Ok(u64::from(crate::model::DEFAULT_CPU));
    };
    value
        .parse::<u8>()
        .ok()
        .filter(|cpus| kumoba::SANDBOX_VCPUS.contains(cpus))
        .map(u64::from)
        .ok_or_else(|| {
            format!(
                "{name} must be a whole number of vCPUs from {} to {}, not {value}",
                kumoba::SANDBOX_VCPUS.start(),
                kumoba::SANDBOX_VCPUS.end()
            )
        })
}

pub fn min_free_disk_bytes(lookup: impl Fn(&str) -> Option<OsString>) -> Result<u64, String> {
    let mib = mib(
        &lookup,
        "KUMOBAD_MIN_FREE_DISK_MIB",
        DEFAULT_MIN_FREE_DISK_MIB,
        0..=u64::MAX >> 20,
    )?;
    Ok(mib << 20)
}

pub fn prune_stopped_on_disk_pressure_ms(
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Result<Option<u64>, String> {
    let name = "KUMOBAD_PRUNE_STOPPED_ON_DISK_PRESSURE_MS";
    setting(&lookup, name)?
        .map(|value| {
            value
                .parse::<u64>()
                .map_err(|_| format!("{name} must be a whole number of milliseconds, not {value}"))
        })
        .transpose()
}

pub fn memory_budget(
    lookup: impl Fn(&str) -> Option<OsString>,
    host_memory: impl FnOnce() -> Result<HostMemory, String>,
) -> Result<Option<MemoryBudget>, String> {
    match setting(&lookup, "KUMOBAD_ADMIT_BY_MEMORY")?.as_deref() {
        None | Some("0") => return Ok(None),
        Some("1") => {}
        Some(other) => {
            return Err(format!(
                "KUMOBAD_ADMIT_BY_MEMORY must be 0 or 1, not {other}"
            ));
        }
    }
    let reserved_mib = reserved_mib(&lookup)?;
    let memory = host_memory()?;
    let budget_mib = memory.mib.saturating_sub(reserved_mib);
    let smallest = u64::from(*kumoba::SANDBOX_MEMORY_MIB.start());
    if budget_mib < smallest {
        return Err(format!(
            "KUMOBAD_ADMIT_BY_MEMORY leaves {budget_mib} MiB for sandboxes: {} MiB of memory less KUMOBAD_RESERVED_MEMORY_MIB={reserved_mib}, and the smallest sandbox takes {smallest} MiB",
            memory.mib
        ));
    }
    Ok(Some(MemoryBudget {
        budget_mib,
        host_memory_mib: memory.mib,
        memory_from: memory.from,
        reserved_mib,
    }))
}

pub fn resolve(
    lookup: impl Fn(&str) -> Option<OsString>,
    host_memory: impl FnOnce() -> Result<HostMemory, String>,
    host_cpus: impl FnOnce() -> Result<HostCpus, String>,
) -> Result<MaxRunning, String> {
    let reserved_mib = reserved_mib(&lookup)?;
    let sandbox_mib = mib(
        &lookup,
        "KUMOBAD_SANDBOX_MEMORY_MIB",
        u64::from(crate::model::DEFAULT_MEMORY_MIB),
        u64::from(*kumoba::SANDBOX_MEMORY_MIB.start())
            ..=u64::from(*kumoba::SANDBOX_MEMORY_MIB.end()),
    )?;
    let sandbox_cpus = sandbox_cpus(&lookup)?;
    let fixed = |value: usize| MaxRunning {
        value,
        source: Source::Fixed,
    };
    let Some(value) = setting(&lookup, "KUMOBAD_MAX_RUNNING")? else {
        return Ok(fixed(DEFAULT_MAX_RUNNING));
    };
    if value.eq_ignore_ascii_case("auto") {
        let memory = host_memory()?;
        let cpus = host_cpus()?;
        return Ok(MaxRunning {
            value: auto_limit(
                memory.mib,
                reserved_mib,
                sandbox_mib,
                cpus.count,
                sandbox_cpus,
            ),
            source: Source::Auto {
                host_memory_mib: memory.mib,
                memory_from: memory.from,
                reserved_mib,
                sandbox_mib,
                host_cpus: cpus.count,
                cpus_from: cpus.from,
                sandbox_cpus,
            },
        });
    }
    value
        .parse::<usize>()
        .ok()
        .filter(|count| (1..=kumoba::MAX_RUNNING_LIMIT).contains(count))
        .map(fixed)
        .ok_or_else(|| {
            format!(
                "KUMOBAD_MAX_RUNNING must be auto or a whole number from 1 to {}, not {value}",
                kumoba::MAX_RUNNING_LIMIT
            )
        })
}

fn cgroup_file_limit(path: &Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hierarchy {
    Unified,
    Legacy,
}

fn cgroup_limit(
    proc_self_cgroup: &str,
    root: &Path,
    controller: &str,
    read: impl Fn(Hierarchy, &Path) -> Option<u64>,
) -> Option<u64> {
    proc_self_cgroup
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, ':');
            let (_, controllers, path) = (fields.next()?, fields.next()?, fields.next()?);
            let (mount, hierarchy) = if controllers.is_empty() {
                (root.to_path_buf(), Hierarchy::Unified)
            } else if controllers.split(',').any(|name| name == controller) {
                (root.join(controller), Hierarchy::Legacy)
            } else {
                return None;
            };
            Path::new(path)
                .ancestors()
                .filter_map(|cgroup| cgroup.strip_prefix("/").ok())
                .filter_map(|cgroup| read(hierarchy, &mount.join(cgroup)))
                .min()
        })
        .min()
}

pub fn cgroup_memory_limit(proc_self_cgroup: &str, root: &Path) -> Option<u64> {
    cgroup_limit(proc_self_cgroup, root, "memory", |hierarchy, cgroup| {
        cgroup_file_limit(&cgroup.join(match hierarchy {
            Hierarchy::Unified => "memory.max",
            Hierarchy::Legacy => "memory.limit_in_bytes",
        }))
    })
}

pub fn cpus_in_quota(quota: u64, period: u64) -> Option<u64> {
    (period > 0).then(|| (quota / period).max(1))
}

pub fn cpu_max_cpus(cpu_max: &str) -> Option<u64> {
    let mut fields = cpu_max.split_whitespace();
    let (quota, period) = (fields.next()?, fields.next()?);
    if fields.next().is_some() {
        return None;
    }
    cpus_in_quota(quota.parse().ok()?, period.parse().ok()?)
}

pub fn cgroup_cpu_limit(proc_self_cgroup: &str, root: &Path) -> Option<u64> {
    cgroup_limit(
        proc_self_cgroup,
        root,
        "cpu",
        |hierarchy, cgroup| match hierarchy {
            Hierarchy::Unified => {
                cpu_max_cpus(&std::fs::read_to_string(cgroup.join("cpu.max")).ok()?)
            }
            Hierarchy::Legacy => cpus_in_quota(
                cgroup_file_limit(&cgroup.join("cpu.cfs_quota_us"))?,
                cgroup_file_limit(&cgroup.join("cpu.cfs_period_us"))?,
            ),
        },
    )
}

pub fn effective_memory(total_bytes: u64, cgroup_bytes: Option<u64>) -> HostMemory {
    let (mib, by_cgroup) = memory_mib(total_bytes, cgroup_bytes);
    HostMemory {
        mib,
        from: if by_cgroup {
            CountedFrom::Cgroup
        } else {
            CountedFrom::Host
        },
    }
}

pub fn effective_cpus(available: u64, cgroup_cpus: Option<u64>) -> HostCpus {
    let count = capped(available, cgroup_cpus);
    HostCpus {
        count,
        from: if count < available {
            CountedFrom::Cgroup
        } else {
            CountedFrom::Host
        },
    }
}

verus! {

const MIB: u64 = 1024 * 1024;
pub const MAX_RUNNING_LIMIT: usize = 1024;

pub fn auto_limit(
    host_memory_mib: u64,
    reserved_mib: u64,
    sandbox_mib: u64,
    host_cpus: u64,
    sandbox_cpus: u64,
) -> (r: usize)
    ensures
        1 <= r <= MAX_RUNNING_LIMIT,
        r == 1 || (r * sandbox_mib <= host_memory_mib - reserved_mib && r * sandbox_cpus <= host_cpus),
        (sandbox_mib > 0 && sandbox_cpus > 0 && r < MAX_RUNNING_LIMIT) ==> ((r + 1) * sandbox_mib
            > host_memory_mib - reserved_mib || (r + 1) * sandbox_cpus > host_cpus),
{
    let left = host_memory_mib.saturating_sub(reserved_mib);
    let by_memory = left.checked_div(sandbox_mib).unwrap_or(0);
    let by_cpus = host_cpus.checked_div(sandbox_cpus).unwrap_or(0);
    proof {
        if sandbox_mib > 0 {
            quotient_bounds(left as int, sandbox_mib as int);
        }
        if sandbox_cpus > 0 {
            quotient_bounds(host_cpus as int, sandbox_cpus as int);
        }
    }
    let fits = if by_memory < by_cpus {
        by_memory
    } else {
        by_cpus
    };
    let r = if fits < 1 {
        1
    } else if fits > MAX_RUNNING_LIMIT as u64 {
        MAX_RUNNING_LIMIT
    } else {
        usize::try_from(fits).unwrap_or(MAX_RUNNING_LIMIT)
    };
    proof {
        if r > 1 {
            assert(r <= fits);
            assert(r * sandbox_mib <= by_memory * sandbox_mib) by (nonlinear_arith)
                requires
                    r <= fits <= by_memory,
            ;
            assert(r * sandbox_cpus <= by_cpus * sandbox_cpus) by (nonlinear_arith)
                requires
                    r <= fits <= by_cpus,
            ;
        }
        if sandbox_mib > 0 && sandbox_cpus > 0 && r < MAX_RUNNING_LIMIT {
            assert(r >= fits);
            if fits == by_memory {
                assert((r + 1) * sandbox_mib >= (by_memory + 1) * sandbox_mib) by (nonlinear_arith)
                    requires
                        r >= by_memory,
                ;
            } else {
                assert((r + 1) * sandbox_cpus >= (by_cpus + 1) * sandbox_cpus) by (nonlinear_arith)
                    requires
                        r >= by_cpus,
                ;
            }
        }
    }
    r
}

proof fn quotient_bounds(x: int, d: int)
    requires
        0 <= x,
        0 < d,
    ensures
        (x / d) * d <= x < (x / d + 1) * d,
{
    vstd::arithmetic::div_mod::lemma_fundamental_div_mod(x, d);
    vstd::arithmetic::div_mod::lemma_mod_pos_bound(x, d);
    assert((x / d + 1) * d == (x / d) * d + d) by (nonlinear_arith);
    assert(d * (x / d) == (x / d) * d) by (nonlinear_arith);
}

fn memory_mib(total_bytes: u64, cgroup_bytes: Option<u64>) -> (r: (u64, bool))
    ensures
        r.0 * MIB <= total_bytes,
        cgroup_bytes matches Some(limit) ==> r.0 * MIB <= limit,
        (r.0 + 1) * MIB > total_bytes || (cgroup_bytes matches Some(limit) && (r.0 + 1) * MIB > limit),
        r.1 == (cgroup_bytes matches Some(limit) && limit < total_bytes),
{
    let bytes = capped(total_bytes, cgroup_bytes);
    proof {
        quotient_bounds(bytes as int, MIB as int);
    }
    (bytes / MIB, bytes < total_bytes)
}

fn capped(available: u64, limit: Option<u64>) -> (r: u64)
    ensures
        r <= available,
        limit matches Some(limit) ==> r <= limit,
        r == available || limit == Some(r),
{
    match limit {
        Some(limit) if limit < available => limit,
        _ => available,
    }
}

}

#[cfg(target_os = "macos")]
fn physical_memory() -> Result<u64, String> {
    let mut bytes = 0u64;
    let mut size = size_of::<u64>();
    let status = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&raw mut bytes).cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if status == 0 && bytes > 0 {
        Ok(bytes)
    } else {
        Err(format!(
            "kumobad cannot read the host memory size: {}",
            std::io::Error::last_os_error()
        ))
    }
}

#[cfg(not(target_os = "macos"))]
fn physical_memory() -> Result<u64, String> {
    let pages = unsafe { libc::sysconf(libc::_SC_PHYS_PAGES) };
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    match (u64::try_from(pages), u64::try_from(page_size)) {
        (Ok(pages), Ok(page_size)) if pages > 0 && page_size > 0 => {
            Ok(pages.saturating_mul(page_size))
        }
        _ => Err(format!(
            "kumobad cannot read the host memory size: {}",
            std::io::Error::last_os_error()
        )),
    }
}

pub fn host_memory() -> Result<HostMemory, String> {
    let cgroup = std::fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|text| cgroup_memory_limit(&text, Path::new("/sys/fs/cgroup")));
    Ok(effective_memory(physical_memory()?, cgroup))
}

#[cfg(target_os = "linux")]
fn available_cpus() -> Result<u64, String> {
    let mut set = unsafe { std::mem::zeroed::<libc::cpu_set_t>() };
    let status = unsafe { libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &raw mut set) };
    if status == 0
        && let Ok(count) = u64::try_from(unsafe { libc::CPU_COUNT(&set) })
        && count > 0
    {
        return Ok(count);
    }
    match u64::try_from(unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }) {
        Ok(count) if count > 0 => Ok(count),
        _ => Err(format!(
            "kumobad cannot count the host CPUs: {}",
            std::io::Error::last_os_error()
        )),
    }
}

#[cfg(not(target_os = "linux"))]
fn available_cpus() -> Result<u64, String> {
    std::thread::available_parallelism()
        .map(|count| u64::try_from(count.get()).unwrap_or(u64::MAX))
        .map_err(|error| format!("kumobad cannot count the host CPUs: {error}"))
}

pub fn host_cpus() -> Result<HostCpus, String> {
    let cgroup = std::fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|text| cgroup_cpu_limit(&text, Path::new("/sys/fs/cgroup")));
    Ok(effective_cpus(available_cpus()?, cgroup))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const GIB: u64 = 1024;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let pairs: HashMap<String, OsString> = pairs
            .iter()
            .map(|(name, value)| (name.to_string(), OsString::from(value)))
            .collect();
        move |name| pairs.get(name).cloned()
    }

    fn memory(mib: u64) -> impl FnOnce() -> Result<HostMemory, String> {
        move || {
            Ok(HostMemory {
                mib,
                from: CountedFrom::Host,
            })
        }
    }

    fn no_memory() -> Result<HostMemory, String> {
        panic!("host memory read for a fixed limit")
    }

    fn cpus(count: u64) -> impl FnOnce() -> Result<HostCpus, String> {
        move || {
            Ok(HostCpus {
                count,
                from: CountedFrom::Host,
            })
        }
    }

    fn no_cpus() -> Result<HostCpus, String> {
        panic!("host CPUs read for a fixed limit")
    }

    #[test]
    fn auto_divides_what_is_left_after_the_reserve() {
        assert_eq!(auto_limit(16 * GIB, 2048, 8192, 1024, 1), 1);
        assert_eq!(auto_limit(64 * GIB, 2048, 8192, 1024, 1), 7);
        assert_eq!(auto_limit(16 * GIB, 2048, 4096, 1024, 1), 3);
        assert_eq!(auto_limit(15_872, 2048, 4096, 1024, 1), 3);
        assert_eq!(auto_limit(15_872, 2048, 8192, 1024, 1), 1);
        assert_eq!(auto_limit(64 * GIB, 0, 4096, 1024, 1), 16);
    }

    #[test]
    fn auto_runs_at_least_one_and_at_most_the_runtime_limit() {
        assert_eq!(auto_limit(1024, 2048, 4096, 1024, 1), 1);
        assert_eq!(auto_limit(0, 0, 4096, 1024, 1), 1);
        assert_eq!(
            auto_limit(u64::MAX, 0, 1, u64::MAX, 1),
            kumoba::MAX_RUNNING_LIMIT
        );
        assert_eq!(auto_limit(4096, 0, 0, 1024, 1), 1);
    }

    #[test]
    fn defaults_to_four_fixed_slots() {
        assert_eq!(
            resolve(env(&[]), no_memory, no_cpus),
            Ok(MaxRunning {
                value: 4,
                source: Source::Fixed
            })
        );
        assert_eq!(
            resolve(env(&[("KUMOBAD_MAX_RUNNING", " ")]), no_memory, no_cpus)
                .map(|limit| limit.value),
            Ok(4)
        );
    }

    #[test]
    fn takes_a_fixed_count() {
        assert_eq!(
            resolve(env(&[("KUMOBAD_MAX_RUNNING", "12")]), no_memory, no_cpus),
            Ok(MaxRunning {
                value: 12,
                source: Source::Fixed
            })
        );
    }

    #[test]
    fn auto_uses_the_reference_size_and_reserve() {
        let limit = resolve(
            env(&[
                ("KUMOBAD_MAX_RUNNING", "auto"),
                ("KUMOBAD_SANDBOX_MEMORY_MIB", "8192"),
            ]),
            memory(64 * GIB),
            cpus(64),
        )
        .unwrap();
        assert_eq!(
            limit,
            MaxRunning {
                value: 7,
                source: Source::Auto {
                    host_memory_mib: 64 * GIB,
                    memory_from: CountedFrom::Host,
                    reserved_mib: 2048,
                    sandbox_mib: 8192,
                    host_cpus: 64,
                    cpus_from: CountedFrom::Host,
                    sandbox_cpus: 2,
                },
            }
        );
        assert_eq!(
            resolve(
                env(&[("KUMOBAD_MAX_RUNNING", "AUTO")]),
                memory(16 * GIB),
                cpus(64)
            )
            .unwrap()
            .value,
            3
        );
        assert_eq!(
            resolve(
                env(&[
                    ("KUMOBAD_MAX_RUNNING", "auto"),
                    ("KUMOBAD_RESERVED_MEMORY_MIB", "0"),
                ]),
                memory(16 * GIB),
                cpus(64),
            )
            .unwrap()
            .value,
            4
        );
    }

    #[test]
    fn auto_caps_the_limit_by_the_cpus_sandboxes_get() {
        let limit = resolve(
            env(&[
                ("KUMOBAD_MAX_RUNNING", "auto"),
                ("KUMOBAD_SANDBOX_MEMORY_MIB", "8192"),
            ]),
            memory(64 * GIB),
            cpus(4),
        )
        .unwrap();
        assert_eq!(
            limit,
            MaxRunning {
                value: 2,
                source: Source::Auto {
                    host_memory_mib: 64 * GIB,
                    memory_from: CountedFrom::Host,
                    reserved_mib: 2048,
                    sandbox_mib: 8192,
                    host_cpus: 4,
                    cpus_from: CountedFrom::Host,
                    sandbox_cpus: 2,
                },
            }
        );
        for (host_cpus, sandbox_cpus, slots) in [
            (4, "1", 4),
            (4, "4", 1),
            (5, "2", 2),
            (1, "2", 1),
            (2, "8", 1),
            (128, "1", 7),
        ] {
            let limit = resolve(
                env(&[
                    ("KUMOBAD_MAX_RUNNING", "auto"),
                    ("KUMOBAD_SANDBOX_MEMORY_MIB", "8192"),
                    ("KUMOBAD_SANDBOX_CPUS", sandbox_cpus),
                ]),
                memory(64 * GIB),
                cpus(host_cpus),
            )
            .unwrap();
            assert_eq!(limit.value, slots, "{host_cpus} CPUs, {sandbox_cpus} each");
        }
    }

    #[test]
    fn a_fixed_limit_ignores_the_cpus() {
        assert_eq!(
            resolve(
                env(&[("KUMOBAD_MAX_RUNNING", "12"), ("KUMOBAD_SANDBOX_CPUS", "8"),]),
                no_memory,
                no_cpus
            ),
            Ok(MaxRunning {
                value: 12,
                source: Source::Fixed
            })
        );
    }

    #[test]
    fn auto_takes_any_size_a_create_can_ask_for() {
        for (sandbox, slots) in [("256", 248), ("16384", 3)] {
            let limit = resolve(
                env(&[
                    ("KUMOBAD_MAX_RUNNING", "auto"),
                    ("KUMOBAD_SANDBOX_MEMORY_MIB", sandbox),
                    ("KUMOBAD_SANDBOX_CPUS", "1"),
                ]),
                memory(64 * GIB),
                cpus(1024),
            )
            .unwrap();
            assert_eq!(limit.value, slots, "{sandbox}");
        }
    }

    #[test]
    fn auto_reports_a_host_memory_or_cpu_failure() {
        let failed = resolve(
            env(&[("KUMOBAD_MAX_RUNNING", "auto")]),
            || Err("no memory".to_string()),
            no_cpus,
        );
        assert_eq!(failed, Err("no memory".to_string()));
        let failed = resolve(
            env(&[("KUMOBAD_MAX_RUNNING", "auto")]),
            memory(16 * GIB),
            || Err("no cpus".to_string()),
        );
        assert_eq!(failed, Err("no cpus".to_string()));
    }

    #[test]
    fn refuses_a_limit_that_is_neither_a_count_nor_auto() {
        for value in ["abc", "0", "-1", "2.5", "1025", "four"] {
            let error =
                resolve(env(&[("KUMOBAD_MAX_RUNNING", value)]), no_memory, no_cpus).unwrap_err();
            assert!(error.contains("KUMOBAD_MAX_RUNNING"), "{value}: {error}");
            assert!(error.contains(value), "{value}: {error}");
        }
    }

    #[test]
    fn refuses_sizes_that_a_create_could_not_ask_for() {
        for (name, value) in [
            ("KUMOBAD_RESERVED_MEMORY_MIB", "lots"),
            ("KUMOBAD_RESERVED_MEMORY_MIB", "-1"),
            ("KUMOBAD_SANDBOX_MEMORY_MIB", "0"),
            ("KUMOBAD_SANDBOX_MEMORY_MIB", "4"),
            ("KUMOBAD_SANDBOX_MEMORY_MIB", "255"),
            ("KUMOBAD_SANDBOX_MEMORY_MIB", "16385"),
            ("KUMOBAD_SANDBOX_MEMORY_MIB", "4G"),
            ("KUMOBAD_SANDBOX_CPUS", "0"),
            ("KUMOBAD_SANDBOX_CPUS", "9"),
            ("KUMOBAD_SANDBOX_CPUS", "-1"),
            ("KUMOBAD_SANDBOX_CPUS", "1.5"),
            ("KUMOBAD_SANDBOX_CPUS", "two"),
            ("KUMOBAD_SANDBOX_CPUS", "256"),
        ] {
            let error = resolve(
                env(&[("KUMOBAD_MAX_RUNNING", "auto"), (name, value)]),
                memory(16 * GIB),
                cpus(8),
            )
            .unwrap_err();
            assert!(error.contains(name), "{name}={value}: {error}");
            assert!(error.contains(value), "{name}={value}: {error}");
            let fixed = resolve(
                env(&[("KUMOBAD_MAX_RUNNING", "4"), (name, value)]),
                no_memory,
                no_cpus,
            );
            assert!(fixed.is_err(), "{name}={value} with a fixed limit");
        }
    }

    fn write(root: &Path, relative: &str, contents: &str) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    #[test]
    fn reads_the_cgroup_v2_limit_of_the_daemon_or_its_parents() {
        let root = tempfile::tempdir().unwrap();
        let cgroup = "0::/system.slice/kumobad.service\n";
        assert_eq!(cgroup_memory_limit(cgroup, root.path()), None);
        write(
            root.path(),
            "system.slice/kumobad.service/memory.max",
            "max\n",
        );
        write(root.path(), "system.slice/memory.max", "max\n");
        assert_eq!(cgroup_memory_limit(cgroup, root.path()), None);
        write(
            root.path(),
            "system.slice/kumobad.service/memory.max",
            "8589934592\n",
        );
        assert_eq!(cgroup_memory_limit(cgroup, root.path()), Some(8 << 30));
        write(root.path(), "system.slice/memory.max", "4294967296\n");
        assert_eq!(cgroup_memory_limit(cgroup, root.path()), Some(4 << 30));
    }

    #[test]
    fn reads_the_cgroup_v1_memory_controller() {
        let root = tempfile::tempdir().unwrap();
        let cgroup = "12:cpu,cpuacct:/kumobad\n4:memory:/kumobad\n1:name=systemd:/kumobad\n";
        write(
            root.path(),
            "memory/kumobad/memory.limit_in_bytes",
            "9223372036854771712\n",
        );
        assert_eq!(
            cgroup_memory_limit(cgroup, root.path()),
            Some(9_223_372_036_854_771_712)
        );
        assert_eq!(
            effective_memory(16 << 30, Some(9_223_372_036_854_771_712)),
            HostMemory {
                mib: 16 * GIB,
                from: CountedFrom::Host
            }
        );
        write(
            root.path(),
            "memory/kumobad/memory.limit_in_bytes",
            "6442450944\n",
        );
        assert_eq!(cgroup_memory_limit(cgroup, root.path()), Some(6 << 30));
    }

    #[test]
    fn finds_a_container_limit_mounted_at_the_hierarchy_root() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "memory.max", "2147483648\n");
        assert_eq!(
            cgroup_memory_limit("0::/docker/0123abcd\n", root.path()),
            Some(2 << 30)
        );
        write(root.path(), "memory/memory.limit_in_bytes", "1073741824\n");
        assert_eq!(
            cgroup_memory_limit("5:memory:/docker/0123abcd\n", root.path()),
            Some(1 << 30)
        );
    }

    #[test]
    fn ignores_unparseable_cgroup_lines_and_files() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "kumobad/memory.max", "garbage\n");
        assert_eq!(
            cgroup_memory_limit("0::/kumobad\nnot a line\n", root.path()),
            None
        );
        assert_eq!(cgroup_memory_limit("", root.path()), None);
    }

    #[test]
    fn a_lower_cgroup_limit_caps_the_host_memory() {
        assert_eq!(
            effective_memory(64 << 30, Some(16 << 30)),
            HostMemory {
                mib: 16 * GIB,
                from: CountedFrom::Cgroup
            }
        );
        assert_eq!(
            effective_memory(64 << 30, None),
            HostMemory {
                mib: 64 * GIB,
                from: CountedFrom::Host
            }
        );
        assert_eq!(
            auto_limit(
                effective_memory(64 << 30, Some(16 << 30)).mib,
                2048,
                8192,
                64,
                2
            ),
            1
        );
    }

    #[test]
    fn a_cpu_max_quota_counts_whole_cpus() {
        assert_eq!(cpu_max_cpus("max 100000\n"), None);
        assert_eq!(cpu_max_cpus("200000 100000\n"), Some(2));
        assert_eq!(cpu_max_cpus("250000 100000"), Some(2));
        assert_eq!(cpu_max_cpus("50000 100000\n"), Some(1));
        assert_eq!(cpu_max_cpus("1000 100000"), Some(1));
        assert_eq!(cpu_max_cpus("400000 50000"), Some(8));
        for malformed in [
            "",
            "max",
            "200000",
            "200000 0",
            "-1 100000",
            "2.5 1",
            "200000 100000 1",
            "two 100000",
        ] {
            assert_eq!(cpu_max_cpus(malformed), None, "{malformed:?}");
        }
        assert_eq!(cpus_in_quota(150_000, 100_000), Some(1));
        assert_eq!(cpus_in_quota(0, 100_000), Some(1));
        assert_eq!(cpus_in_quota(100_000, 0), None);
    }

    #[test]
    fn reads_the_cgroup_v2_cpu_quota_of_the_daemon_or_its_parents() {
        let root = tempfile::tempdir().unwrap();
        let cgroup = "0::/system.slice/kumobad.service\n";
        assert_eq!(cgroup_cpu_limit(cgroup, root.path()), None);
        write(
            root.path(),
            "system.slice/kumobad.service/cpu.max",
            "max 100000\n",
        );
        write(root.path(), "system.slice/cpu.max", "max 100000\n");
        assert_eq!(cgroup_cpu_limit(cgroup, root.path()), None);
        write(
            root.path(),
            "system.slice/kumobad.service/cpu.max",
            "600000 100000\n",
        );
        assert_eq!(cgroup_cpu_limit(cgroup, root.path()), Some(6));
        write(root.path(), "system.slice/cpu.max", "350000 100000\n");
        assert_eq!(cgroup_cpu_limit(cgroup, root.path()), Some(3));
        write(root.path(), "system.slice/cpu.max", "garbage\n");
        assert_eq!(cgroup_cpu_limit(cgroup, root.path()), Some(6));
        write(
            root.path(),
            "system.slice/kumobad.service/cpu.max",
            "max 100000\n",
        );
        write(root.path(), "system.slice/cpu.max", "200000 100000\n");
        assert_eq!(cgroup_cpu_limit(cgroup, root.path()), Some(2));
    }

    #[test]
    fn reads_the_cgroup_v1_cpu_controller() {
        let root = tempfile::tempdir().unwrap();
        let cgroup = "12:cpu,cpuacct:/kumobad\n4:memory:/kumobad\n";
        write(root.path(), "cpu/kumobad/cpu.cfs_quota_us", "-1\n");
        write(root.path(), "cpu/kumobad/cpu.cfs_period_us", "100000\n");
        assert_eq!(cgroup_cpu_limit(cgroup, root.path()), None);
        write(root.path(), "cpu/kumobad/cpu.cfs_quota_us", "300000\n");
        assert_eq!(cgroup_cpu_limit(cgroup, root.path()), Some(3));
        write(root.path(), "cpu/kumobad/cpu.cfs_period_us", "0\n");
        assert_eq!(cgroup_cpu_limit(cgroup, root.path()), None);
        assert_eq!(cgroup_memory_limit(cgroup, root.path()), None);
    }

    #[test]
    fn a_tighter_parent_cgroup_v1_quota_wins() {
        let root = tempfile::tempdir().unwrap();
        let cgroup = "3:cpu,cpuacct:/system.slice/kumobad.service\n";
        write(
            root.path(),
            "cpu/system.slice/kumobad.service/cpu.cfs_quota_us",
            "800000\n",
        );
        write(
            root.path(),
            "cpu/system.slice/kumobad.service/cpu.cfs_period_us",
            "100000\n",
        );
        assert_eq!(cgroup_cpu_limit(cgroup, root.path()), Some(8));
        write(root.path(), "cpu/system.slice/cpu.cfs_quota_us", "250000\n");
        write(
            root.path(),
            "cpu/system.slice/cpu.cfs_period_us",
            "100000\n",
        );
        assert_eq!(cgroup_cpu_limit(cgroup, root.path()), Some(2));
    }

    #[test]
    fn a_lower_cgroup_cpu_quota_caps_the_host_cpus() {
        assert_eq!(
            effective_cpus(16, Some(4)),
            HostCpus {
                count: 4,
                from: CountedFrom::Cgroup
            }
        );
        for cgroup in [None, Some(16), Some(64)] {
            assert_eq!(
                effective_cpus(16, cgroup),
                HostCpus {
                    count: 16,
                    from: CountedFrom::Host
                },
                "{cgroup:?}"
            );
        }
        assert_eq!(
            auto_limit(64 * GIB, 2048, 8192, effective_cpus(64, Some(4)).count, 2),
            2
        );
    }

    #[test]
    fn the_source_serializes_for_the_capacity_reply() {
        assert_eq!(
            serde_json::to_value(Source::Fixed).unwrap(),
            serde_json::json!({"mode": "fixed"})
        );
        assert_eq!(
            serde_json::to_value(Source::Auto {
                host_memory_mib: 65536,
                memory_from: CountedFrom::Cgroup,
                reserved_mib: 2048,
                sandbox_mib: 8192,
                host_cpus: 4,
                cpus_from: CountedFrom::Host,
                sandbox_cpus: 2,
            })
            .unwrap(),
            serde_json::json!({
                "mode": "auto",
                "hostMemoryMib": 65536,
                "memoryFrom": "cgroup",
                "reservedMib": 2048,
                "sandboxMib": 8192,
                "hostCpus": 4,
                "cpusFrom": "host",
                "sandboxCpus": 2,
            })
        );
    }

    #[test]
    fn a_host_smaller_than_one_sandbox_is_flagged() {
        let auto = |host| Source::Auto {
            host_memory_mib: host,
            memory_from: CountedFrom::Host,
            reserved_mib: 2048,
            sandbox_mib: 4096,
            host_cpus: 1,
            cpus_from: CountedFrom::Host,
            sandbox_cpus: 2,
        };
        assert!(short_of_one_sandbox(&auto(4096)));
        assert!(short_of_one_sandbox(&auto(6143)));
        assert!(!short_of_one_sandbox(&auto(6144)));
        assert!(!short_of_one_sandbox(&Source::Fixed));
    }

    #[test]
    fn a_host_with_fewer_cpus_than_one_sandbox_is_flagged() {
        let auto = |host_cpus, sandbox_cpus| Source::Auto {
            host_memory_mib: 64 * GIB,
            memory_from: CountedFrom::Host,
            reserved_mib: 2048,
            sandbox_mib: 4096,
            host_cpus,
            cpus_from: CountedFrom::Cgroup,
            sandbox_cpus,
        };
        assert!(short_of_cpus_for_one_sandbox(&auto(1, 2)));
        assert!(short_of_cpus_for_one_sandbox(&auto(7, 8)));
        assert!(!short_of_cpus_for_one_sandbox(&auto(2, 2)));
        assert!(!short_of_cpus_for_one_sandbox(&auto(1, 1)));
        assert!(!short_of_cpus_for_one_sandbox(&Source::Fixed));
        assert!(!short_of_one_sandbox(&auto(1, 2)));
    }

    #[test]
    fn memory_admission_is_off_unless_asked_for() {
        assert_eq!(memory_budget(env(&[]), no_memory), Ok(None));
        assert_eq!(
            memory_budget(env(&[("KUMOBAD_ADMIT_BY_MEMORY", "0")]), no_memory),
            Ok(None)
        );
        assert_eq!(
            memory_budget(
                env(&[
                    ("KUMOBAD_ADMIT_BY_MEMORY", " "),
                    ("KUMOBAD_RESERVED_MEMORY_MIB", "lots"),
                ]),
                no_memory
            ),
            Ok(None)
        );
    }

    #[test]
    fn the_memory_budget_is_what_is_left_after_the_reserve() {
        assert_eq!(
            memory_budget(env(&[("KUMOBAD_ADMIT_BY_MEMORY", "1")]), memory(16 * GIB)),
            Ok(Some(MemoryBudget {
                budget_mib: 14 * GIB,
                host_memory_mib: 16 * GIB,
                memory_from: CountedFrom::Host,
                reserved_mib: 2048,
            }))
        );
        let budget = memory_budget(
            env(&[
                ("KUMOBAD_ADMIT_BY_MEMORY", "1"),
                ("KUMOBAD_RESERVED_MEMORY_MIB", "0"),
            ]),
            || {
                Ok(HostMemory {
                    mib: 8 * GIB,
                    from: CountedFrom::Cgroup,
                })
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            (budget.budget_mib, budget.memory_from),
            (8 * GIB, CountedFrom::Cgroup)
        );
    }

    #[test]
    fn a_memory_budget_too_small_for_one_sandbox_stops_kumobad() {
        for host in [2048, 2303, 0] {
            let error =
                memory_budget(env(&[("KUMOBAD_ADMIT_BY_MEMORY", "1")]), memory(host)).unwrap_err();
            assert!(error.contains("KUMOBAD_RESERVED_MEMORY_MIB"), "{error}");
        }
        assert!(
            memory_budget(env(&[("KUMOBAD_ADMIT_BY_MEMORY", "1")]), memory(2304))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn memory_admission_takes_only_0_or_1_and_reports_host_memory_failures() {
        for value in ["yes", "true", "2", "on"] {
            let error =
                memory_budget(env(&[("KUMOBAD_ADMIT_BY_MEMORY", value)]), no_memory).unwrap_err();
            assert!(
                error.contains("KUMOBAD_ADMIT_BY_MEMORY"),
                "{value}: {error}"
            );
            assert!(error.contains(value), "{value}: {error}");
        }
        assert_eq!(
            memory_budget(env(&[("KUMOBAD_ADMIT_BY_MEMORY", "1")]), || Err(
                "no memory".to_string()
            )),
            Err("no memory".to_string())
        );
    }

    #[test]
    fn the_minimum_free_disk_is_a_size_in_mib() {
        assert_eq!(min_free_disk_bytes(env(&[])), Ok(1 << 30));
        assert_eq!(
            min_free_disk_bytes(env(&[("KUMOBAD_MIN_FREE_DISK_MIB", "0")])),
            Ok(0)
        );
        assert_eq!(
            min_free_disk_bytes(env(&[("KUMOBAD_MIN_FREE_DISK_MIB", "2048")])),
            Ok(2 << 30)
        );
        for value in ["-1", "2G", "lots", "1.5", "17592186044416"] {
            let error =
                min_free_disk_bytes(env(&[("KUMOBAD_MIN_FREE_DISK_MIB", value)])).unwrap_err();
            assert!(
                error.contains("KUMOBAD_MIN_FREE_DISK_MIB"),
                "{value}: {error}"
            );
        }
    }

    #[test]
    fn pruning_on_disk_pressure_is_off_unless_given_an_age() {
        let name = "KUMOBAD_PRUNE_STOPPED_ON_DISK_PRESSURE_MS";
        assert_eq!(prune_stopped_on_disk_pressure_ms(env(&[])), Ok(None));
        assert_eq!(
            prune_stopped_on_disk_pressure_ms(env(&[(name, " ")])),
            Ok(None)
        );
        assert_eq!(
            prune_stopped_on_disk_pressure_ms(env(&[(name, "0")])),
            Ok(Some(0))
        );
        assert_eq!(
            prune_stopped_on_disk_pressure_ms(env(&[(name, "300000")])),
            Ok(Some(300_000))
        );
        for value in ["-1", "5m", "off", "1.5"] {
            let error = prune_stopped_on_disk_pressure_ms(env(&[(name, value)])).unwrap_err();
            assert!(error.contains(name), "{value}: {error}");
            assert!(error.contains(value), "{value}: {error}");
        }
    }

    #[test]
    fn this_host_reports_its_memory() {
        let memory = host_memory().unwrap();
        assert!(memory.mib > 0);
    }

    #[test]
    fn this_host_counts_its_cpus() {
        assert!(host_cpus().unwrap().count > 0);
    }
}
