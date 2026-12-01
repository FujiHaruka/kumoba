use serde::Serialize;
use std::{ffi::OsString, ops::RangeInclusive, path::Path};

const DEFAULT_MAX_RUNNING: usize = 4;
const DEFAULT_RESERVED_MIB: u64 = 2048;
const DEFAULT_MIN_FREE_DISK_MIB: u64 = 1024;
const MIB: u64 = 1024 * 1024;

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
        memory_from: MemoryFrom,
        reserved_mib: u64,
        sandbox_mib: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MemoryFrom {
    Host,
    Cgroup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostMemory {
    pub mib: u64,
    pub from: MemoryFrom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryBudget {
    pub budget_mib: u64,
    pub host_memory_mib: u64,
    pub memory_from: MemoryFrom,
    pub reserved_mib: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaxRunning {
    pub value: usize,
    pub source: Source,
}

pub fn auto_limit(host_memory_mib: u64, reserved_mib: u64, sandbox_mib: u64) -> usize {
    let slots = host_memory_mib
        .saturating_sub(reserved_mib)
        .checked_div(sandbox_mib)
        .unwrap_or(0);
    usize::try_from(slots)
        .unwrap_or(usize::MAX)
        .clamp(1, kumoba::MAX_RUNNING_LIMIT)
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
) -> Result<MaxRunning, String> {
    let reserved_mib = reserved_mib(&lookup)?;
    let sandbox_mib = mib(
        &lookup,
        "KUMOBAD_SANDBOX_MEMORY_MIB",
        u64::from(crate::model::DEFAULT_MEMORY_MIB),
        u64::from(*kumoba::SANDBOX_MEMORY_MIB.start())
            ..=u64::from(*kumoba::SANDBOX_MEMORY_MIB.end()),
    )?;
    let fixed = |value: usize| MaxRunning {
        value,
        source: Source::Fixed,
    };
    let Some(value) = setting(&lookup, "KUMOBAD_MAX_RUNNING")? else {
        return Ok(fixed(DEFAULT_MAX_RUNNING));
    };
    if value.eq_ignore_ascii_case("auto") {
        let memory = host_memory()?;
        return Ok(MaxRunning {
            value: auto_limit(memory.mib, reserved_mib, sandbox_mib),
            source: Source::Auto {
                host_memory_mib: memory.mib,
                memory_from: memory.from,
                reserved_mib,
                sandbox_mib,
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

pub fn cgroup_memory_limit(proc_self_cgroup: &str, root: &Path) -> Option<u64> {
    proc_self_cgroup
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, ':');
            let (_, controllers, path) = (fields.next()?, fields.next()?, fields.next()?);
            let (hierarchy, file) = if controllers.is_empty() {
                (root.to_path_buf(), "memory.max")
            } else if controllers.split(',').any(|name| name == "memory") {
                (root.join("memory"), "memory.limit_in_bytes")
            } else {
                return None;
            };
            Path::new(path)
                .ancestors()
                .filter_map(|cgroup| cgroup.strip_prefix("/").ok())
                .filter_map(|cgroup| cgroup_file_limit(&hierarchy.join(cgroup).join(file)))
                .min()
        })
        .min()
}

pub fn effective_memory(total_bytes: u64, cgroup_bytes: Option<u64>) -> HostMemory {
    match cgroup_bytes {
        Some(limit) if limit < total_bytes => HostMemory {
            mib: limit / MIB,
            from: MemoryFrom::Cgroup,
        },
        _ => HostMemory {
            mib: total_bytes / MIB,
            from: MemoryFrom::Host,
        },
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
                from: MemoryFrom::Host,
            })
        }
    }

    fn no_memory() -> Result<HostMemory, String> {
        panic!("host memory read for a fixed limit")
    }

    #[test]
    fn auto_divides_what_is_left_after_the_reserve() {
        assert_eq!(auto_limit(16 * GIB, 2048, 8192), 1);
        assert_eq!(auto_limit(64 * GIB, 2048, 8192), 7);
        assert_eq!(auto_limit(16 * GIB, 2048, 4096), 3);
        assert_eq!(auto_limit(15_872, 2048, 4096), 3);
        assert_eq!(auto_limit(15_872, 2048, 8192), 1);
        assert_eq!(auto_limit(64 * GIB, 0, 4096), 16);
    }

    #[test]
    fn auto_runs_at_least_one_and_at_most_the_runtime_limit() {
        assert_eq!(auto_limit(1024, 2048, 4096), 1);
        assert_eq!(auto_limit(0, 0, 4096), 1);
        assert_eq!(auto_limit(u64::MAX, 0, 1), kumoba::MAX_RUNNING_LIMIT);
        assert_eq!(auto_limit(4096, 0, 0), 1);
    }

    #[test]
    fn defaults_to_four_fixed_slots() {
        assert_eq!(
            resolve(env(&[]), no_memory),
            Ok(MaxRunning {
                value: 4,
                source: Source::Fixed
            })
        );
        assert_eq!(
            resolve(env(&[("KUMOBAD_MAX_RUNNING", " ")]), no_memory).map(|limit| limit.value),
            Ok(4)
        );
    }

    #[test]
    fn takes_a_fixed_count() {
        assert_eq!(
            resolve(env(&[("KUMOBAD_MAX_RUNNING", "12")]), no_memory),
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
        )
        .unwrap();
        assert_eq!(
            limit,
            MaxRunning {
                value: 7,
                source: Source::Auto {
                    host_memory_mib: 64 * GIB,
                    memory_from: MemoryFrom::Host,
                    reserved_mib: 2048,
                    sandbox_mib: 8192,
                },
            }
        );
        assert_eq!(
            resolve(env(&[("KUMOBAD_MAX_RUNNING", "AUTO")]), memory(16 * GIB))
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
                memory(16 * GIB)
            )
            .unwrap()
            .value,
            4
        );
    }

    #[test]
    fn auto_takes_any_size_a_create_can_ask_for() {
        for (sandbox, slots) in [("256", 248), ("16384", 3)] {
            let limit = resolve(
                env(&[
                    ("KUMOBAD_MAX_RUNNING", "auto"),
                    ("KUMOBAD_SANDBOX_MEMORY_MIB", sandbox),
                ]),
                memory(64 * GIB),
            )
            .unwrap();
            assert_eq!(limit.value, slots, "{sandbox}");
        }
    }

    #[test]
    fn auto_reports_a_host_memory_failure() {
        let failed = resolve(env(&[("KUMOBAD_MAX_RUNNING", "auto")]), || {
            Err("no memory".to_string())
        });
        assert_eq!(failed, Err("no memory".to_string()));
    }

    #[test]
    fn refuses_a_limit_that_is_neither_a_count_nor_auto() {
        for value in ["abc", "0", "-1", "2.5", "1025", "four"] {
            let error = resolve(env(&[("KUMOBAD_MAX_RUNNING", value)]), no_memory).unwrap_err();
            assert!(error.contains("KUMOBAD_MAX_RUNNING"), "{value}: {error}");
            assert!(error.contains(value), "{value}: {error}");
        }
    }

    #[test]
    fn refuses_memory_settings_that_are_not_sizes() {
        for (name, value) in [
            ("KUMOBAD_RESERVED_MEMORY_MIB", "lots"),
            ("KUMOBAD_RESERVED_MEMORY_MIB", "-1"),
            ("KUMOBAD_SANDBOX_MEMORY_MIB", "0"),
            ("KUMOBAD_SANDBOX_MEMORY_MIB", "4"),
            ("KUMOBAD_SANDBOX_MEMORY_MIB", "255"),
            ("KUMOBAD_SANDBOX_MEMORY_MIB", "16385"),
            ("KUMOBAD_SANDBOX_MEMORY_MIB", "4G"),
        ] {
            let error = resolve(
                env(&[("KUMOBAD_MAX_RUNNING", "auto"), (name, value)]),
                memory(16 * GIB),
            )
            .unwrap_err();
            assert!(error.contains(name), "{name}={value}: {error}");
            let fixed = resolve(
                env(&[("KUMOBAD_MAX_RUNNING", "4"), (name, value)]),
                no_memory,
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
                from: MemoryFrom::Host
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
                from: MemoryFrom::Cgroup
            }
        );
        assert_eq!(
            effective_memory(64 << 30, None),
            HostMemory {
                mib: 64 * GIB,
                from: MemoryFrom::Host
            }
        );
        assert_eq!(
            auto_limit(effective_memory(64 << 30, Some(16 << 30)).mib, 2048, 8192),
            1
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
                memory_from: MemoryFrom::Cgroup,
                reserved_mib: 2048,
                sandbox_mib: 8192,
            })
            .unwrap(),
            serde_json::json!({
                "mode": "auto",
                "hostMemoryMib": 65536,
                "memoryFrom": "cgroup",
                "reservedMib": 2048,
                "sandboxMib": 8192,
            })
        );
    }

    #[test]
    fn a_host_smaller_than_one_sandbox_is_flagged() {
        let auto = |host| Source::Auto {
            host_memory_mib: host,
            memory_from: MemoryFrom::Host,
            reserved_mib: 2048,
            sandbox_mib: 4096,
        };
        assert!(short_of_one_sandbox(&auto(4096)));
        assert!(short_of_one_sandbox(&auto(6143)));
        assert!(!short_of_one_sandbox(&auto(6144)));
        assert!(!short_of_one_sandbox(&Source::Fixed));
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
                memory_from: MemoryFrom::Host,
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
                    from: MemoryFrom::Cgroup,
                })
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            (budget.budget_mib, budget.memory_from),
            (8 * GIB, MemoryFrom::Cgroup)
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
}
