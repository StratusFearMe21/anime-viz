use std::{
    num::NonZeroUsize,
    path::{Path, PathBuf},
};

#[cfg(not(target_os = "macos"))]
use ort::{device::Device, memory::DeviceType, session::builder::SessionBuilder};
use ort::{
    environment::Environment,
    session::{Session, SessionOutputs, builder::AutoDevicePolicy},
    value::{Outlet, PrimitiveTensorElementType, Shape, TensorElementType},
};

use crate::Error;

#[derive(Clone, Copy)]
enum Provider {
    #[cfg(any(
        all(
            target_os = "linux",
            target_env = "gnu",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "windows", target_env = "msvc", target_arch = "x86_64")
    ))]
    Cuda,
    #[cfg(target_os = "macos")]
    CoreMl,
    #[cfg(not(target_os = "macos"))]
    OpenVino,
    Cpu,
}

const PROVIDERS: &[Provider] = &[
    #[cfg(any(
        all(
            target_os = "linux",
            target_env = "gnu",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "windows", target_env = "msvc", target_arch = "x86_64")
    ))]
    Provider::Cuda,
    #[cfg(target_os = "macos")]
    Provider::CoreMl,
    #[cfg(not(target_os = "macos"))]
    Provider::OpenVino,
    Provider::Cpu,
];

impl Provider {
    fn name(self) -> &'static str {
        match self {
            #[cfg(any(
                all(
                    target_os = "linux",
                    target_env = "gnu",
                    any(target_arch = "x86_64", target_arch = "aarch64")
                ),
                all(target_os = "windows", target_env = "msvc", target_arch = "x86_64")
            ))]
            Self::Cuda => "CUDA",
            #[cfg(target_os = "macos")]
            Self::CoreMl => "CoreML",
            #[cfg(not(target_os = "macos"))]
            Self::OpenVino => "OpenVINO",
            Self::Cpu => "CPU",
        }
    }
}

#[cfg(not(target_os = "macos"))]
const OPENVINO_EP: &str = "OpenVINOExecutionProvider";

pub(crate) fn pre_cuda_model_path(path: &Path) -> Option<PathBuf> {
    let baseline = path
        .parent()?
        .join("baseline-pre-cuda")
        .join(path.file_name()?);
    baseline.is_file().then_some(baseline)
}

pub(crate) struct SessionConfig {
    path: PathBuf,
    pre_cuda_path: Option<PathBuf>,
    environment: Environment,
    threads: NonZeroUsize,
}

impl SessionConfig {
    pub(crate) fn new(
        path: &Path,
        environment: &Environment,
        threads: NonZeroUsize,
    ) -> Result<Self, Error> {
        if i32::try_from(threads.get()).is_err() {
            return Err(Error::InvalidThreadCount);
        }
        let path = std::path::absolute(path).map_err(|source| Error::ResolveModelPath {
            path: path.into(),
            source,
        })?;
        Ok(Self {
            pre_cuda_path: pre_cuda_model_path(&path),
            path,
            environment: environment.clone(),
            threads,
        })
    }

    fn model_path(&self, provider: Provider) -> &Path {
        match provider {
            #[cfg(any(
                all(
                    target_os = "linux",
                    target_env = "gnu",
                    any(target_arch = "x86_64", target_arch = "aarch64")
                ),
                all(target_os = "windows", target_env = "msvc", target_arch = "x86_64")
            ))]
            Provider::Cuda => &self.path,
            _ => self.pre_cuda_path.as_deref().unwrap_or(&self.path),
        }
    }

    fn open(&self, provider: Provider, path: &Path) -> ort::Result<Session> {
        let builder = Session::builder(&self.environment)?
            .with_intra_threads(self.threads.get())?
            .with_no_environment_execution_providers()?
            .with_auto_device(AutoDevicePolicy::PreferCPU)?;
        let mut builder = match provider {
            #[cfg(any(
                all(
                    target_os = "linux",
                    target_env = "gnu",
                    any(target_arch = "x86_64", target_arch = "aarch64")
                ),
                all(target_os = "windows", target_env = "msvc", target_arch = "x86_64")
            ))]
            Provider::Cuda => builder.with_execution_providers([ort::ep::CUDA::default()
                .with_tf32(false)
                .build()
                .error_on_failure()])?,
            #[cfg(target_os = "macos")]
            Provider::CoreMl => builder.with_execution_providers([ort::ep::CoreML::default()
                .build()
                .error_on_failure()])?,
            #[cfg(not(target_os = "macos"))]
            Provider::OpenVino => self.with_openvino(builder)?,
            // Select ONNX Runtime's CPU EP explicitly so plugins cannot join this session.
            Provider::Cpu => builder.with_devices(
                self.environment
                    .devices()
                    .filter(|device| matches!(device.ep(), Ok("CPUExecutionProvider"))),
                None,
            )?,
        };
        // Resolve symlinks so external data is found beside the selected graph.
        let resolved = path.canonicalize();
        builder.commit_from_file(resolved.as_deref().unwrap_or(path))
    }

    #[cfg(not(target_os = "macos"))]
    fn with_openvino(&self, builder: SessionBuilder) -> ort::Result<SessionBuilder> {
        let device = self.openvino_device();
        let device = if let Some(device) = device {
            device
        } else {
            let path = openvino_plugin_path()
                .ok_or_else(|| ort::Error::new("OpenVINO plugin not installed"))?;
            let path = std::path::absolute(&path).map_err(|error| {
                ort::Error::new(format!(
                    "resolve OpenVINO plugin {}: {error}",
                    path.display()
                ))
            })?;
            let registration = self.environment.register_ep_library(OPENVINO_EP, path);
            // Another session using this environment may have registered the plugin.
            match self.openvino_device() {
                Some(device) => device,
                None => {
                    registration?;
                    return Err(ort::Error::new("OpenVINO plugin found no CPU or GPU"));
                }
            }
        };
        let config = serde_json::json!({
            "CPU": {
                "INFERENCE_PRECISION_HINT": "f32",
                "INFERENCE_NUM_THREADS": self.threads.get(),
            },
            "GPU": { "INFERENCE_PRECISION_HINT": "f32" },
        });
        Ok(builder.with_devices(
            [device],
            Some(&[(format!("{OPENVINO_EP}.load_config"), config.to_string())]),
        )?)
    }

    #[cfg(not(target_os = "macos"))]
    fn openvino_device(&self) -> Option<Device<'_>> {
        self.environment
            .devices()
            .filter(|device| matches!(device.ep(), Ok(OPENVINO_EP)))
            .filter_map(|device| {
                let priority = match device.hardware_device().ty() {
                    DeviceType::GPU => 0,
                    DeviceType::CPU => 1,
                    _ => return None,
                };
                Some((priority, device))
            })
            .min_by_key(|(priority, _)| *priority)
            .map(|(_, device)| device)
    }

    pub(crate) fn open_cpu(&self) -> Result<Session, Error> {
        self.open(Provider::Cpu, &self.path)
            .map_err(|source| Error::LoadModel {
                path: self.path.clone(),
                source,
            })
    }

    fn open_preferred<M>(
        &self,
        providers: &'static [Provider],
        inspect: fn(&Session) -> Result<M, Error>,
    ) -> Result<(Session, M, &'static [Provider]), Error> {
        for (index, provider) in providers.iter().enumerate() {
            let path = self.model_path(*provider);
            let result = self
                .open(*provider, path)
                .map_err(|source| Error::LoadModel {
                    path: path.to_owned(),
                    source,
                })
                .and_then(|session| Ok((inspect(&session)?, session)));
            match result {
                Ok((model, session)) => {
                    tracing::info!(model = %path.display(), "Using ONNX Runtime {} execution provider", provider.name());
                    return Ok((session, model, &providers[index..]));
                }
                Err(error) if matches!(provider, Provider::Cpu) => return Err(error),
                Err(error) => {
                    tracing::info!(
                        %error,
                        cause = std::error::Error::source(&error).map(tracing::field::display),
                        model = %path.display(),
                        "{} session unavailable", provider.name()
                    );
                }
            }
        }
        unreachable!("the provider order ends with CPU");
    }
}

#[cfg(not(target_os = "macos"))]
fn openvino_plugin_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("OSCILI_OPENVINO_EP") {
        return Some(path.into());
    }
    let path = std::env::current_exe().ok()?.with_file_name(format!(
        "{}onnxruntime_providers_openvino_plugin{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX,
    ));
    path.is_file().then_some(path)
}

pub(crate) struct InferenceSession<M> {
    session: Session,
    model: M,
    inspect: fn(&Session) -> Result<M, Error>,
    fallback: Option<(SessionConfig, &'static [Provider])>,
}

impl<M: Eq> InferenceSession<M> {
    pub(crate) fn load(
        config: SessionConfig,
        inspect: fn(&Session) -> Result<M, Error>,
    ) -> Result<Self, Error> {
        let (session, model, providers) = config.open_preferred(PROVIDERS, inspect)?;
        Ok(Self {
            session,
            model,
            inspect,
            fallback: (providers.len() > 1).then_some((config, providers)),
        })
    }

    pub(crate) fn from_session(
        session: Session,
        inspect: fn(&Session) -> Result<M, Error>,
    ) -> Result<Self, Error> {
        let model = inspect(&session)?;
        Ok(Self {
            session,
            model,
            inspect,
            fallback: None,
        })
    }

    pub(crate) fn model(&self) -> M
    where
        M: Copy,
    {
        self.model
    }

    pub(crate) fn model_ref(&self) -> &M {
        &self.model
    }

    pub(crate) fn run<T>(
        &mut self,
        chunk: usize,
        total: usize,
        mut run: impl FnMut(&mut Session) -> ort::Result<T>,
        on_error: impl FnOnce(ort::Error) -> Error,
    ) -> Result<T, Error> {
        loop {
            match run(&mut self.session) {
                Ok(output) => return Ok(output),
                Err(error) => {
                    let Some((config, providers)) = &mut self.fallback else {
                        return Err(on_error(error));
                    };
                    tracing::warn!(%error, "{} inference failed on chunk {chunk}/{total}. Trying the next provider", providers[0].name());
                    let (session, model, next) =
                        config.open_preferred(&providers[1..], self.inspect)?;
                    if model != self.model {
                        return Err(Error::ModelChanged(config.model_path(next[0]).to_owned()));
                    }
                    self.session = session;
                    *providers = next;
                    if next.len() == 1 {
                        self.fallback = None;
                    }
                }
            }
        }
    }
}

pub(crate) fn validate_outlets(
    outlets: &[Outlet],
    expected: &[(&'static str, TensorElementType, &[i64])],
    invalid: fn(&'static str) -> Error,
) -> Result<(), Error> {
    if outlets.len() != expected.len() {
        return Err(invalid("unexpected number of inputs or outputs"));
    }
    for &(name, element, dimensions) in expected {
        let outlet = outlets
            .iter()
            .find(|outlet| outlet.name() == name)
            .ok_or_else(|| invalid(name))?;
        let shape = outlet.dtype().tensor_shape().ok_or_else(|| invalid(name))?;
        if outlet.dtype().tensor_type() != Some(element)
            || shape.len() != dimensions.len()
            || !shape
                .iter()
                .zip(dimensions)
                .enumerate()
                .all(|(axis, (actual, expected))| {
                    actual == expected
                        || (axis == 1 && dimensions[0] == -1 && name != "waveform" && *actual == -1)
                })
        {
            return Err(invalid(name));
        }
    }
    Ok(())
}

pub(crate) fn tensor_output<'a, T: PrimitiveTensorElementType>(
    outputs: &'a SessionOutputs<'_>,
    name: &'static str,
    invalid: fn(&'static str) -> Error,
) -> Result<(&'a Shape, &'a [T]), Error> {
    Ok(outputs
        .get(name)
        .ok_or_else(|| invalid(name))?
        .try_extract_tensor::<T>()?)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use ort::{inputs, value::Tensor};
    use tempfile::tempdir;

    use super::*;

    // Opset 17 graph: Identity(x: float32[1]) -> y: float32[1].
    const IDENTITY_ONNX: &[u8] = b"\x08\x08:>\n\x10\n\x01x\x12\x01y\"\x08Identity\x12\x08identity\
          Z\x0f\n\x01x\x12\n\n\x08\x08\x01\x12\x04\n\x02\x08\x01\
          b\x0f\n\x01y\x12\n\n\x08\x08\x01\x12\x04\n\x02\x08\x01B\x04\n\x00\x10\x11";

    #[test]
    fn provider_fallback_uses_the_pre_cuda_graph() -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempdir()?;
        let primary = directory.path().join("identity.onnx");
        let baseline_dir = directory.path().join("baseline-pre-cuda");
        let baseline = baseline_dir.join("identity.onnx");
        fs::create_dir(&baseline_dir)?;
        fs::write(&primary, b"invalid ONNX")?;
        fs::write(&baseline, IDENTITY_ONNX)?;

        let environment = ort::init().with_telemetry(false).build()?;
        let config = SessionConfig::new(&primary, &environment, NonZeroUsize::MIN)?;
        assert!(matches!(
            config.open_cpu(),
            Err(Error::LoadModel { path, .. }) if path == primary
        ));
        let mut session = InferenceSession::load(config, |_| Ok(()))?;
        let value = session.run(
            1,
            1,
            |session| {
                let input = Tensor::from_array(([1], vec![7.0_f32]))?;
                let outputs = session.run(inputs![input])?;
                Ok(outputs["y"].try_extract_tensor::<f32>()?.1[0])
            },
            Error::from,
        )?;
        assert_eq!(value, 7.0);
        drop(session);

        fs::remove_file(baseline)?;
        fs::write(&primary, IDENTITY_ONNX)?;
        let config = SessionConfig::new(&primary, &environment, NonZeroUsize::MIN)?;
        config.open_preferred(&[Provider::Cpu], |_| Ok(()))?;
        Ok(())
    }
}
