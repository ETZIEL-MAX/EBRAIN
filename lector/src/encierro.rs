//! El programa se quita permisos antes de interpretar un archivo que pudo hacer cualquiera.
//!
//! En Linux queda sin poder abrir archivos, usar la red ni lanzar programas, y con topes de memoria
//! y de procesador. Windows solo permite, sin instalar nada como administrador, el tope de memoria
//! y no lanzar programas.

/// Leer un archivo de 100 MB cabe con holgura.
const MEMORIA: u64 = 1024 * 1024 * 1024;

#[cfg(target_os = "linux")]
pub fn encerrar() -> Result<(), String> {
    use rustix::process::{Resource, Rlimit, setrlimit};

    let topes = [
        (Resource::As, MEMORIA),
        // El cerebro también cuenta el tiempo, pero de reloj y desde fuera.
        (Resource::Cpu, 120),
        (Resource::Fsize, 0),
        (Resource::Core, 0),
    ];
    for (recurso, tope) in topes {
        let tope = Rlimit {
            current: Some(tope),
            maximum: Some(tope),
        };
        setrlimit(recurso, tope).map_err(|error| error.to_string())?;
    }
    filtrar().map_err(|error| error.to_string())
}

/// Una lista de lo permitido: lo que se agregue a Linux mañana también queda prohibido.
#[cfg(target_os = "linux")]
fn filtrar() -> Result<(), Box<dyn std::error::Error>> {
    use seccompiler::{BpfProgram, SeccompAction, SeccompFilter, apply_filter_all_threads};

    let permitidas = [
        // Memoria.
        libc::SYS_brk,
        libc::SYS_madvise,
        libc::SYS_mmap,
        libc::SYS_mprotect,
        libc::SYS_mremap,
        libc::SYS_munmap,
        // Hilos. Uno nuevo hereda este filtro.
        libc::SYS_clone,
        libc::SYS_clone3,
        libc::SYS_exit,
        libc::SYS_exit_group,
        libc::SYS_futex,
        libc::SYS_gettid,
        libc::SYS_rseq,
        libc::SYS_sched_getaffinity,
        libc::SYS_sched_yield,
        libc::SYS_set_robust_list,
        libc::SYS_rt_sigaction,
        libc::SYS_rt_sigprocmask,
        libc::SYS_rt_sigreturn,
        libc::SYS_sigaltstack,
        // Reloj y azar.
        libc::SYS_clock_gettime,
        libc::SYS_clock_nanosleep,
        libc::SYS_getrandom,
        // Solo sobre lo que ya está abierto: la entrada, la salida y lo del runtime.
        libc::SYS_close,
        libc::SYS_epoll_ctl,
        libc::SYS_epoll_pwait,
        libc::SYS_fstat,
        libc::SYS_lseek,
        libc::SYS_read,
        libc::SYS_write,
        libc::SYS_writev,
        #[cfg(target_arch = "x86_64")]
        libc::SYS_epoll_wait,
    ];
    let filtro = SeccompFilter::new(
        permitidas
            .into_iter()
            .map(|llamada| (llamada, Vec::new()))
            .collect(),
        SeccompAction::Errno(libc::EPERM as u32),
        SeccompAction::Allow,
        std::env::consts::ARCH.try_into()?,
    )?;
    let programa: BpfProgram = filtro.try_into()?;
    // El runtime ya tiene hilos.
    apply_filter_all_threads(&programa)?;
    Ok(())
}

#[cfg(windows)]
pub fn encerrar() -> Result<(), String> {
    use std::mem::{size_of, zeroed};
    use std::ptr::{from_ref, null};

    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
        JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let error = || std::io::Error::last_os_error().to_string();
    // SAFETY: la estructura solo tiene números, así que en ceros es válida, y vive más que las
    // llamadas. El trabajo no se cierra a propósito: dura lo que dure el proceso.
    unsafe {
        let trabajo = CreateJobObjectW(null(), null());
        if trabajo.is_null() {
            return Err(error());
        }
        let mut limites: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        limites.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        limites.BasicLimitInformation.ActiveProcessLimit = 1;
        limites.ProcessMemoryLimit = MEMORIA as usize;
        let puesto = SetInformationJobObject(
            trabajo,
            JobObjectExtendedLimitInformation,
            from_ref(&limites).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if puesto == 0 || AssignProcessToJobObject(trabajo, GetCurrentProcess()) == 0 {
            return Err(error());
        }
    }
    Ok(())
}
