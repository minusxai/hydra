// Run probes under the same Docker constraints as the workload. The optional
// arithmetic kernel runs only inside the configured digest-pinned Python image.
use super::*;
const QUERY: &str = r#"for d in /drivers/[nN][vV]*; do
  if [ -d "$d" ] && [ ! -L "$d" ] && [ -e "$d/libcuda.so.1.1" ]; then basename "$d"; fi
done"#;
const ARITHMETIC: &str = r#"import ctypes as c, signal
signal.alarm(15)
cuda=c.CDLL('libcuda.so.1')
def call(name,*args):
    if getattr(cuda,'cu'+name)(*args): raise RuntimeError(name)
call('Init',0)
count=c.c_int()
call('DeviceGetCount',c.byref(count))
if count.value!=1: raise RuntimeError('Expected one device')
ctx=c.c_void_p()
call('CtxCreate_v2',c.byref(ctx),0,0)
try:
    ptx=b""".version 7.0
.target sm_70
.address_size 64
.visible .entry add(.param .u64 output, .param .u32 a, .param .u32 b)
{
.reg .b64 %rd<2>;
.reg .b32 %r<4>;
ld.param.u64 %rd1, [output];
ld.param.u32 %r1, [a];
ld.param.u32 %r2, [b];
add.s32 %r3, %r1, %r2;
st.global.u32 [%rd1], %r3;
ret;
}"""
    mod,fn=c.c_void_p(),c.c_void_p()
    call('ModuleLoadData',c.byref(mod),ptx)
    call('ModuleGetFunction',c.byref(fn),mod,b'add')
    dev=c.c_uint64()
    call('MemAlloc_v2',c.byref(dev),c.c_size_t(4))
    a,b,result=c.c_uint32(17),c.c_uint32(25),c.c_uint32()
    params=(c.c_void_p*3)(c.addressof(dev),c.addressof(a),c.addressof(b))
    call('LaunchKernel',fn,1,1,1,1,1,1,0,None,params,None)
    call('CtxSynchronize')
    call('MemcpyDtoH_v2',c.byref(result),dev,c.c_size_t(4))
    print(result.value)
finally:
    call('CtxDestroy_v2',ctx)"#;
fn run(cfg: &Value, flags: &[String], args: &[&str]) -> Result<String> {
    let mut all = vec![
        "run",
        "--rm",
        "--pull=never",
        "--network=none",
        "--read-only",
        "--user=1000:1000",
        "--security-opt=no-new-privileges",
        "--cap-drop=ALL",
        "--pids-limit=128",
        "--cpus=1",
        "--memory=1g",
        "--memory-swap=1g",
        "--tmpfs=/tmp:rw,size=128m",
        "--init",
    ];
    all.extend(flags.iter().map(String::as_str));
    all.extend_from_slice(args);
    docker(cfg, &all)
}
fn driver_flags(name: &str) -> Result<Vec<String>> {
    ensure!(
        matches(r"(?i)^nv[a-z0-9_-]+\.inf_(?:amd64|arm64)_[a-f0-9]+$", name),
        "Invalid WSL driver"
    );
    let mount = |file: &str, target: &str| {
        format!("--mount=type=bind,source=/usr/lib/wsl/{file},target={target},readonly")
    };
    let same = |file: &str| mount(file, &format!("/usr/lib/wsl/{file}"));
    Ok(vec![
        "--device=/dev/dxg:/dev/dxg:rw".into(),
        "--env=LD_LIBRARY_PATH=/usr/lib/wsl/lib".into(),
        mount("lib/nvidia-smi", "/usr/local/bin/nvidia-smi"),
        same("lib/libdxcore.so"),
        same("lib/libcuda.so.1"),
        same("lib/libnvidia-ml.so.1"),
        same(&format!("drivers/{name}")),
    ])
}
pub(super) fn probe(cfg: &Value) -> Result<Vec<String>> {
    ensure!(cfg["cudaDocker"] == true, "Docker CUDA disabled");
    let probe = cfg.get("cudaProbeImage").map(string).transpose()?;
    if let Some(p) = probe {
        ensure!(
            matches(r"^([a-z0-9][a-zA-Z0-9_./:-]*@)?sha256:[a-f0-9]{64}$", p),
            "Invalid probe image"
        )
    }
    let check = |flags: Vec<String>| -> Result<Vec<String>> {
        let id = run(
            cfg,
            &flags,
            &[
                "--entrypoint=nvidia-smi",
                IMAGE,
                "--query-gpu=uuid",
                "--format=csv,noheader",
            ],
        )?;
        ensure!(
            matches(
                r"(?i)^GPU-[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$",
                id.trim(),
            ),
            "Expected a single GPU"
        );
        if let Some(p) = probe {
            let answer = run(
                cfg,
                &flags,
                &["--entrypoint=python3", p, "-I", "-c", ARITHMETIC],
            )?;
            ensure!(answer.trim() == "42", "GPU arithmetic failed");
        }
        Ok(flags)
    };
    if let Ok(flags) = check(vec!["--gpus=device=0".into()]) {
        return Ok(flags);
    }
    let release = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    ensure!(
        matches(r"(?i)(^|[\\/])wsl(\.exe)?$", string(&cfg["docker"])?)
            || matches("(?i)microsoft.*wsl", &release),
        "No GPU runtime"
    );
    let name = run(
        cfg,
        &[],
        &[
            "--mount=type=bind,source=/usr/lib/wsl/drivers,target=/drivers,readonly",
            "--entrypoint=/bin/sh",
            IMAGE,
            "-ec",
            QUERY,
        ],
    )?;
    check(driver_flags(name.trim())?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn single_wsl_driver_only() {
        let flags = driver_flags("nv_disp.inf_amd64_aabbcc").unwrap();
        assert_eq!(flags.len(), 7);
        assert!(flags[6].ends_with("nv_disp.inf_amd64_aabbcc,readonly"));
        for bad in [
            "nv_disp.inf_amd64_aabbcc,other",
            "nv/../../file",
            "amd.inf_amd64_aabbcc",
        ] {
            assert!(driver_flags(bad).is_err())
        }
    }
}
