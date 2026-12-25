//! The child's isolation (ADR 0016 A1). Every step is required: there is no best effort and no
//! way to turn it off, and off Linux it always fails.

/// The step that could not be applied.
#[derive(Debug, thiserror::Error)]
#[error("isolation step failed: {0}")]
pub struct IsolationError(pub &'static str);

/// The address space of an extraction child.
pub const ADDRESS_SPACE_BYTES: u64 = 512 * 1024 * 1024;
/// The processor time of an extraction child, which ends one whose parent is gone. Above the
/// wall-clock limit, so that the parent's limit decides while there is a parent. Not a
/// parent-death signal: Linux sends that when the starting thread ends, not the worker.
pub const CPU_SECONDS: u64 = 35;

#[cfg(not(target_os = "linux"))]
pub fn enter() -> Result<(), IsolationError> {
    Err(IsolationError("isolation needs Linux"))
}

#[cfg(target_os = "linux")]
pub use linux::{deny_filesystem, enter};

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeMap;

    use landlock::{
        ABI, Access, AccessFs, CompatLevel, Compatible, Ruleset, RulesetAttr, RulesetStatus,
    };
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
        SeccompRule,
    };

    use super::{ADDRESS_SPACE_BYTES, CPU_SECONDS, IsolationError};

    /// Isolates the calling process, which must have one thread only: closes every descriptor
    /// but the three pipes, limits its resources, gives up new privileges, denies the whole
    /// filesystem, and then allows only the system calls that computing over memory needs.
    pub fn enter() -> Result<(), IsolationError> {
        single_threaded()?;
        close_descriptors()?;
        limit_resources()?;
        rustix::thread::set_no_new_privs(true).map_err(|_| IsolationError("no new privileges"))?;
        deny_filesystem()?;
        restrict_system_calls()
    }

    fn single_threaded() -> Result<(), IsolationError> {
        let tasks = std::fs::read_dir("/proc/self/task").map_err(|_| IsolationError("threads"))?;
        if tasks.count() == 1 {
            Ok(())
        } else {
            Err(IsolationError("threads"))
        }
    }

    fn close_descriptors() -> Result<(), IsolationError> {
        let failed = |_| IsolationError("descriptors");
        let mut open = Vec::new();
        for entry in std::fs::read_dir("/proc/self/fd").map_err(failed)? {
            let name = entry.map_err(failed)?.file_name();
            let descriptor: i32 = name
                .to_str()
                .and_then(|name| name.parse().ok())
                .ok_or(IsolationError("descriptors"))?;
            if descriptor > 2 {
                open.push(descriptor);
            }
        }
        for descriptor in open {
            // SAFETY: the process has one thread and no code that runs later owns a
            // descriptor above the pipes. The listing's own descriptor is closed already,
            // for which `close` fails harmlessly.
            unsafe { libc::close(descriptor) };
        }
        Ok(())
    }

    fn limit_resources() -> Result<(), IsolationError> {
        // A lower limit the host already set stays: it cannot be raised.
        let cpu = getrlimit(Resource::Cpu)
            .maximum
            .map_or(CPU_SECONDS, |maximum| maximum.min(CPU_SECONDS));
        for (resource, limit) in [
            (Resource::Cpu, cpu),
            (Resource::As, ADDRESS_SPACE_BYTES),
            (Resource::Core, 0),
            (Resource::Fsize, 0),
        ] {
            setrlimit(
                resource,
                Rlimit {
                    current: Some(limit),
                    maximum: Some(limit),
                },
            )
            .map_err(|_| IsolationError("resource limits"))?;
        }
        Ok(())
    }

    /// A Landlock domain with no allowed path, for the calling thread. It needs ABI 3 (which
    /// covers truncation) and succeeds only when fully enforced.
    pub fn deny_filesystem() -> Result<(), IsolationError> {
        let failed = |_| IsolationError("filesystem");
        let status = Ruleset::default()
            .set_compatibility(CompatLevel::HardRequirement)
            .handle_access(AccessFs::from_all(ABI::V3))
            .map_err(failed)?
            .create()
            .map_err(failed)?
            .restrict_self()
            .map_err(failed)?;
        if status.ruleset == RulesetStatus::FullyEnforced {
            Ok(())
        } else {
            Err(IsolationError("filesystem"))
        }
    }

    /// Kills the process on any system call outside the list: none that opens a file or reads
    /// path metadata, makes a socket, runs a program or starts a process, traces or reads
    /// another process, signals one, or uses `io_uring`.
    fn restrict_system_calls() -> Result<(), IsolationError> {
        let failed = |_| IsolationError("system calls");
        let mut rules: BTreeMap<i64, Vec<SeccompRule>> = [
            libc::SYS_read,
            libc::SYS_write,
            libc::SYS_close,
            libc::SYS_brk,
            libc::SYS_munmap,
            libc::SYS_mremap,
            libc::SYS_madvise,
            libc::SYS_futex,
            libc::SYS_sched_yield,
            libc::SYS_getrandom,
            libc::SYS_clock_gettime,
            libc::SYS_getpid,
            libc::SYS_gettid,
            libc::SYS_rt_sigaction,
            libc::SYS_rt_sigprocmask,
            libc::SYS_rt_sigreturn,
            libc::SYS_sigaltstack,
            libc::SYS_exit,
            libc::SYS_exit_group,
        ]
        .into_iter()
        .map(|call| (call, Vec::new()))
        .collect();

        let rule = |argument, operator, value| {
            SeccompCondition::new(argument, SeccompCmpArgLen::Dword, operator, value)
                .and_then(|condition| SeccompRule::new(vec![condition]))
                .map_err(failed)
        };
        // Memory, never executable.
        let exec = libc::PROT_EXEC as u64;
        for call in [libc::SYS_mmap, libc::SYS_mprotect] {
            rules.insert(call, vec![rule(2, SeccompCmpOp::MaskedEq(exec), 0)?]);
        }
        // `abort` signals the process itself; no other process.
        let own = u64::from(std::process::id());
        rules.insert(libc::SYS_tgkill, vec![rule(0, SeccompCmpOp::Eq, own)?]);

        let arch = std::env::consts::ARCH.try_into().map_err(failed)?;
        let program: BpfProgram = SeccompFilter::new(
            rules,
            SeccompAction::KillProcess,
            SeccompAction::Allow,
            arch,
        )
        .and_then(TryInto::try_into)
        .map_err(failed)?;
        seccompiler::apply_filter(&program).map_err(|_| IsolationError("system calls"))
    }
}
