//! Windows 额度查询：在 CLI 开始运行前禁止创建子进程。

use std::{
    env,
    ffi::OsStr,
    fs::File,
    io::{self, PipeReader, Read},
    mem::{size_of, size_of_val},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null, null_mut},
};

use windows_sys::Win32::{
    Foundation::{
        DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_BROKEN_PIPE, HANDLE, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    },
    Globalization::{CSTR_EQUAL, CompareStringOrdinal},
    System::Pipes::PeekNamedPipe,
    System::Threading::{
        CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DETACHED_PROCESS,
        DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
        GetExitCodeProcess, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
        PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
        PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess,
        UpdateProcThreadAttribute, WaitForSingleObject,
    },
};

use super::{CliOutput, MAX_REPORT_BYTES};

pub(super) fn spawn_cli(
    program: &Path,
    args: &[&str],
    cwd: &Path,
    overrides: &[(&str, &str)],
) -> io::Result<impl Future<Output = io::Result<CliOutput>> + use<>> {
    // agy 会把 NUL 输入当成交互终端；CREATE_NO_WINDOW 仍可打开 CONIN$。
    // 脱离控制台 + 已到 EOF 的输入管道，避免启动交互式 OAuth。
    let (stdin, stdin_writer) = io::pipe()?;
    drop(stdin_writer);
    let (stdout, stdout_writer) = io::pipe()?;
    let stderr = File::options().write(true).open("NUL")?;
    let stdio = [
        inheritable(&stdin)?,
        inheritable(&stdout_writer)?,
        inheritable(&stderr)?,
    ];
    let handles = stdio.each_ref().map(AsRawHandle::as_raw_handle);

    // agy 在 /usage 启动时也会尝试拉起 MCP/插件。没有父控制台可继承时，
    // uv/node 等可能新建可见终端。限制必须在 CreateProcess 内设置，不能启动后再补。
    const PROCESS_CREATION_CHILD_PROCESS_RESTRICTED: u32 = 1;
    let policy = PROCESS_CREATION_CHILD_PROCESS_RESTRICTED;
    let mut attributes = AttributeList::new(2)?;
    // SAFETY: 属性列表已初始化，两个值在列表销毁前一直有效，不会被移动或修改。
    unsafe {
        win32_ok(UpdateProcThreadAttribute(
            attributes.as_ptr(),
            0,
            PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY as usize,
            (&raw const policy).cast(),
            size_of_val(&policy),
            null_mut(),
            null(),
        ))?;
        win32_ok(UpdateProcThreadAttribute(
            attributes.as_ptr(),
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            handles.as_ptr().cast(),
            size_of_val(&handles),
            null_mut(),
            null(),
        ))?;
    }

    let executable = wide_z(program.as_os_str());
    let directory = wide_z(cwd.as_os_str());
    let mut command = Vec::new();
    append_argument(&mut command, program.as_os_str());
    for arg in args {
        command.push(u16::from(b' '));
        append_argument(&mut command, OsStr::new(arg));
    }
    command.push(0);
    let environment = environment_block(overrides);
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    [
        startup.StartupInfo.hStdInput,
        startup.StartupInfo.hStdOutput,
        startup.StartupInfo.hStdError,
    ] = handles;
    startup.lpAttributeList = attributes.as_ptr();
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: 路径、命令行和环境按 Win32 约定终止，命令行缓冲区可写。
    // 句柄表中的三个句柄均可继承，且持有到 CreateProcessW 返回。
    let process = unsafe {
        win32_ok(CreateProcessW(
            executable.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            1,
            DETACHED_PROCESS | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            environment.as_ptr().cast(),
            directory.as_ptr(),
            &startup.StartupInfo,
            &mut info,
        ))?;
        drop(OwnedHandle::from_raw_handle(info.hThread));
        KillOnDrop(OwnedHandle::from_raw_handle(info.hProcess))
    };
    Ok(read_report(process, stdout))
}

async fn read_report(process: KillOnDrop, stdout: PipeReader) -> io::Result<CliOutput> {
    let wait_handle = process.0.try_clone()?;
    // 超时丢弃 future 时，守护器终止 CLI，工作线程的进程等待也随即结束。
    let result = tokio::task::spawn_blocking(move || collect_report(wait_handle, stdout))
        .await
        .map_err(io::Error::other)?;
    drop(process);
    result
}

fn collect_report(process: OwnedHandle, mut stdout: PipeReader) -> io::Result<CliOutput> {
    const IDLE_WAIT_MS: u32 = 20;
    let handle = process.as_raw_handle();
    let mut bytes = Vec::new();
    loop {
        let delay = if read_available(&mut stdout, &mut bytes)? {
            0
        } else {
            IDLE_WAIT_MS
        };
        // SAFETY: process 持有可等待的句柄，且一直活到本函数返回。
        match unsafe { WaitForSingleObject(handle, delay) } {
            WAIT_TIMEOUT => continue,
            WAIT_OBJECT_0 => break,
            _ => return Err(io::Error::last_os_error()),
        }
    }
    // 并发启动的无关进程可能继承了写端，不能把 EOF 当成 agy 退出的条件。
    // 观察到 agy 退出后排空剩余数据；不再等待无关写端关闭。
    read_available(&mut stdout, &mut bytes)?;
    let mut code = 0;
    // SAFETY: process 仍持有有效的进程句柄，code 是有效输出地址。
    unsafe { win32_ok(GetExitCodeProcess(handle, &mut code))? };
    Ok(CliOutput {
        stdout: bytes,
        exit_success: code == 0,
    })
}

fn read_available(stdout: &mut PipeReader, bytes: &mut Vec<u8>) -> io::Result<bool> {
    let mut available = 0;
    // SAFETY: stdout 持有管道读端，available 为可写的 DWORD。此读端没有其他读者，
    // 因此下方只读 PeekNamedPipe 已确认存在的字节，不会等待将来的写入。
    let status = unsafe {
        PeekNamedPipe(
            stdout.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    };
    if let Err(err) = win32_ok(status) {
        if err.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
            return Ok(false);
        }
        return Err(err);
    }
    if bytes.len() as u64 + u64::from(available) > MAX_REPORT_BYTES {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    if available == 0 {
        return Ok(false);
    }
    let offset = bytes.len();
    bytes.resize(offset + available as usize, 0);
    stdout.read_exact(&mut bytes[offset..])?;
    Ok(true)
}

struct KillOnDrop(OwnedHandle);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        // SAFETY: 使用拥有的进程句柄，而非可复用的 PID。若已退出，此调用无副作用。
        unsafe { TerminateProcess(self.0.as_raw_handle(), 1) };
    }
}

struct AttributeList(Vec<usize>);

impl AttributeList {
    fn new(count: u32) -> io::Result<Self> {
        let mut bytes = 0;
        // SAFETY: 空地址询问所需缓冲区大小；第二次调用提供对齐且足够大的缓冲区。
        unsafe { InitializeProcThreadAttributeList(null_mut(), count, 0, &mut bytes) };
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        unsafe {
            win32_ok(InitializeProcThreadAttributeList(
                storage.as_mut_ptr().cast(),
                count,
                0,
                &mut bytes,
            ))?;
        }
        Ok(Self(storage))
    }

    fn as_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }
}

impl Drop for AttributeList {
    fn drop(&mut self) {
        // SAFETY: 列表已初始化且尚未销毁。
        unsafe { DeleteProcThreadAttributeList(self.as_ptr()) };
    }
}

fn inheritable(handle: &impl AsRawHandle) -> io::Result<OwnedHandle> {
    let mut copy: HANDLE = null_mut();
    // SAFETY: 源句柄在调用期间有效，copy 接收一个由调用方持有的新句柄。
    unsafe {
        let me = GetCurrentProcess();
        win32_ok(DuplicateHandle(
            me,
            handle.as_raw_handle(),
            me,
            &mut copy,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        ))?;
        Ok(OwnedHandle::from_raw_handle(copy))
    }
}

fn win32_ok(success: i32) -> io::Result<()> {
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn wide_z(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}

// Windows argv：双引号前的反斜杠要加倍，结尾反斜杠也不能转义闭合引号。
fn append_argument(line: &mut Vec<u16>, arg: &OsStr) {
    const QUOTE: u16 = b'"' as u16;
    const SLASH: u16 = b'\\' as u16;
    line.push(QUOTE);
    let mut slashes = 0;
    for ch in arg.encode_wide() {
        if ch == SLASH {
            slashes += 1;
            continue;
        }
        let count = if ch == QUOTE {
            2 * slashes + 1
        } else {
            slashes
        };
        line.extend(std::iter::repeat_n(SLASH, count));
        slashes = 0;
        line.push(ch);
    }
    line.extend(std::iter::repeat_n(SLASH, 2 * slashes));
    line.push(QUOTE);
}

fn environment_block(overrides: &[(&str, &str)]) -> Vec<u16> {
    let mut vars: Vec<_> = env::vars_os()
        .filter(|(key, _)| {
            !overrides
                .iter()
                .any(|(name, _)| key.eq_ignore_ascii_case(name))
        })
        .map(|(key, value)| (key.encode_wide().collect::<Vec<_>>(), value))
        .chain(
            overrides
                .iter()
                .map(|(key, value)| (key.encode_utf16().collect(), value.into())),
        )
        .collect();
    // CreateProcessW 的自定义环境块按 Windows 的规则对变量名忽略大小写排序。
    vars.sort_unstable_by(|(a, _), (b, _)| {
        // SAFETY: 两段 UTF-16 切片长度在调用期间有效。
        let cmp = unsafe {
            CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1)
        };
        cmp.cmp(&CSTR_EQUAL)
    });
    let mut block = Vec::new();
    for (key, value) in vars {
        block.extend(key);
        block.push(u16::from(b'='));
        block.extend(value.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

#[cfg(test)]
mod tests {
    use std::os::windows::process::CommandExt;
    use std::{process::Command, time::Duration};
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    use super::*;

    #[tokio::test]
    async fn official_cli_reads_report_even_if_another_process_keeps_stdout_open() {
        // 保留父进程的一份写端，模拟无关子进程在 agy 启动期间继承了写端。
        let (stdout, extra_writer) = io::pipe().unwrap();
        let child = Command::new(env::current_exe().unwrap())
            .args([
                "--list",
                "official_cli_reads_report_even_if_another_process_keeps_stdout_open",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(extra_writer.try_clone().unwrap())
            .spawn()
            .unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            read_report(KillOnDrop(child.into()), stdout),
        )
        .await;
        drop(extra_writer); // 失败时也解除旧实现中的阻塞读，便于测试退出。
        let output = result
            .expect("agy 已退出，读取不应等待无关写端关闭")
            .unwrap();
        assert!(output.exit_success);
        assert!(String::from_utf8_lossy(&output.stdout).contains("keeps_stdout_open: test"));
    }
}
