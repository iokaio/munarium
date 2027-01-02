// SPDX-License-Identifier: Apache-2.0

//! Verified gte ModernBERT ONNX inference.
use crate::backend::{BackendError, EmbeddingBackend, RerankingBackend, ServedIdentity};
use crate::config::Device;
use crate::metrics::Metrics;
use std::sync::Weak;
mod batch;
mod turns;
use crate::manifest::{self, ArtifactError, Expected};
use batch::Request;
use ort::{environment::Environment, session::Session, value::Tensor};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use tokenizers::Tokenizer;

const INT8: &str = "onnx/model_int8.onnx";
const FP16: &str = "onnx/model_fp16.onnx";
// Tiny parameter-free ONNX Relu graph used only to probe CUDA execution.
#[cfg(feature = "cuda")]
const CUDA_PROBE: &[u8] = &[
    8, 8, 58, 67, 10, 12, 10, 1, 120, 18, 1, 121, 34, 4, 82, 101, 108, 117, 18, 17, 108, 101, 110,
    115, 45, 100, 101, 118, 105, 99, 101, 45, 112, 114, 111, 98, 101, 90, 15, 10, 1, 120, 18, 10,
    10, 8, 8, 1, 18, 4, 10, 2, 8, 1, 98, 15, 10, 1, 121, 18, 10, 10, 8, 8, 1, 18, 4, 10, 2, 8, 1,
    66, 4, 10, 0, 16, 17,
];

pub(crate) fn pin(embedding: bool, device: Device) -> (&'static str, &'static [u8], &'static str) {
    match (embedding, device) {
        (true, Device::Cpu) => (
            "gte-modernbert-base-int8",
            include_bytes!("../docs/design/gte-manifests/gte-modernbert-base-int8.json"),
            "e7f32e3c00f91d699e8c43b53106206bcc72bb22",
        ),
        (true, _) => (
            "gte-modernbert-base-f16",
            include_bytes!("../docs/design/gte-manifests/gte-modernbert-base-f16.json"),
            "e7f32e3c00f91d699e8c43b53106206bcc72bb22",
        ),
        (false, Device::Cpu) => (
            "gte-reranker-modernbert-base-int8",
            include_bytes!("../docs/design/gte-manifests/gte-reranker-modernbert-base-int8.json"),
            "f7481e6055501a30fb19d090657df9ec1f79ab2c",
        ),
        (false, _) => (
            "gte-reranker-modernbert-base-f16",
            include_bytes!("../docs/design/gte-manifests/gte-reranker-modernbert-base-f16.json"),
            "f7481e6055501a30fb19d090657df9ec1f79ab2c",
        ),
    }
}

fn environment() -> Result<&'static Environment, ArtifactError> {
    static ENV: OnceLock<Option<Environment>> = OnceLock::new();
    ENV.get_or_init(|| {
        let executable = std::env::current_exe().ok()?;
        let name = if cfg!(windows) {
            "onnxruntime.dll"
        } else {
            "libonnxruntime.so"
        };
        let path = executable.parent()?.join(name);
        ort::init_from(path).ok()?.build().ok()
    })
    .as_ref()
    .ok_or(ArtifactError::LoadFailed)
}

pub(crate) fn cuda_usable() -> bool {
    #[cfg(feature = "cuda")]
    {
        let Ok(env) = environment() else { return false };
        let Ok(builder) = Session::builder(env) else {
            return false;
        };
        let Ok(builder) =
            builder.with_execution_providers([ort::ep::CUDA::default().build().error_on_failure()])
        else {
            return false;
        };
        let Ok(mut builder) = builder.with_disable_cpu_fallback() else {
            return false;
        };
        let Ok(mut session) = builder.commit_from_memory(CUDA_PROBE) else {
            return false;
        };
        let Ok(input) = Tensor::from_array(([1usize], vec![1.0_f32])) else {
            return false;
        };
        session.run(ort::inputs![input]).is_ok()
    }
    #[cfg(not(feature = "cuda"))]
    {
        false
    }
}

pub(crate) struct Gte {
    identity: ServedIdentity,
    tokenizer: Tokenizer,
    model: Mutex<Session>,
    turns: turns::Turns,
    pad: Option<i64>,
}

fn validate_config(config: &[u8], max_tokens: usize) -> Result<(), ArtifactError> {
    let value: serde_json::Value =
        serde_json::from_slice(config).map_err(|_| ArtifactError::LoadFailed)?;
    let positions = value
        .get("max_position_embeddings")
        .and_then(|v| v.as_u64())
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or(ArtifactError::LoadFailed)?;
    if max_tokens < 3 || max_tokens > positions {
        return Err(ArtifactError::ManifestProfileMismatch);
    }
    Ok(())
}
fn validate_pooling(modules: &[u8], pooling: &[u8]) -> Result<(), ArtifactError> {
    let modules: serde_json::Value =
        serde_json::from_slice(modules).map_err(|_| ArtifactError::LoadFailed)?;
    let pooling: serde_json::Value =
        serde_json::from_slice(pooling).map_err(|_| ArtifactError::LoadFailed)?;
    let cls = pooling
        .get("pooling_mode_cls_token")
        .and_then(|v| v.as_bool())
        == Some(true);
    let dim = pooling
        .get("word_embedding_dimension")
        .and_then(|v| v.as_u64())
        == Some(768);
    let others = [
        "pooling_mode_mean_tokens",
        "pooling_mode_max_tokens",
        "pooling_mode_mean_sqrt_len_tokens",
        "pooling_mode_weightedmean_tokens",
        "pooling_mode_lasttoken",
    ]
    .iter()
    .all(|k| pooling.get(k).and_then(|v| v.as_bool()) == Some(false));
    let pool_module = modules.as_array().is_some_and(|m| {
        m.iter().any(|v| {
            v.get("path").and_then(|v| v.as_str()) == Some("1_Pooling")
                && v.get("type").and_then(|v| v.as_str())
                    == Some("sentence_transformers.models.Pooling")
        })
    });
    if cls && dim && others && pool_module {
        Ok(())
    } else {
        Err(ArtifactError::ManifestProfileMismatch)
    }
}
fn parse_tokenizer(bytes: &[u8]) -> Result<Tokenizer, ArtifactError> {
    let mut tokenizer = Tokenizer::from_bytes(bytes).map_err(|_| ArtifactError::LoadFailed)?;
    tokenizer.with_padding(None);
    tokenizer
        .with_truncation(None)
        .map_err(|_| ArtifactError::LoadFailed)?;
    Ok(tokenizer)
}
fn batch_pad<'a>(
    device: Device,
    embedding: bool,
    inputs: impl Iterator<Item = &'a ort::value::ValueType>,
    outputs: impl Iterator<Item = &'a ort::value::ValueType>,
    config: &[u8],
    tokenizer: &Tokenizer,
) -> Result<i64, &'static str> {
    use ort::value::{TensorElementType, ValueType};
    if device != Device::Cuda {
        return Err("INT8 profile");
    }
    let shape = |ty| {
        move |v: &'a ValueType| match v {
            ValueType::Tensor {
                ty: element, shape, ..
            } if *element == ty => Some(&shape[..]),
            _ => None,
        }
    };
    let input: &[i64] = &[-1, -1];
    if !inputs
        .map(shape(TensorElementType::Int64))
        .eq([Some(input); 2])
    {
        return Err("expected two dynamic rank-two int64 inputs");
    }
    let expected: &[i64] = if embedding { &[-1, -1, 768] } else { &[-1, 1] };
    if !outputs
        .map(shape(TensorElementType::Float32))
        .eq([Some(expected)])
    {
        return Err("expected one float32 output with the stage dimensions");
    }
    let value: serde_json::Value = serde_json::from_slice(config).map_err(|_| "invalid config")?;
    value["pad_token_id"]
        .as_u64()
        .and_then(|id| u32::try_from(id).ok())
        .filter(|id| tokenizer.id_to_token(*id).is_some())
        .map(i64::from)
        .ok_or("no configured pad ID in vocabulary")
}

impl Gte {
    pub(crate) fn load(
        directory: &Path,
        digest: &[u8; 32],
        limits: &crate::Limits,
        threads: usize,
        embedding: bool,
        device: Device,
    ) -> Result<Self, ArtifactError> {
        let (name, pinned_manifest, _) = pin(embedding, device);
        if manifest::sha256(pinned_manifest) != *digest {
            return Err(ArtifactError::ManifestProfileMismatch);
        }
        let stage = if embedding { "embedding" } else { "reranking" };
        let onnx = if device == Device::Cpu { INT8 } else { FP16 };
        let embed_files = [
            "config.json",
            "tokenizer.json",
            onnx,
            "modules.json",
            "1_Pooling/config.json",
        ];
        let rerank_files = ["config.json", "tokenizer.json", onnx];
        let files: &[&str] = if embedding {
            &embed_files
        } else {
            &rerank_files
        };
        let mut verified = manifest::verify_directory(
            directory,
            digest,
            Expected {
                stage,
                backend: "gte",
                precision: if device == Device::Cpu { "int8" } else { "f16" },
                dimensions: if embedding { Some(768) } else { None },
                required: files,
            },
        )?;
        if verified.served_model != name {
            return Err(ArtifactError::ManifestProfileMismatch);
        }
        let config = verified.take("config.json")?;
        validate_config(&config, limits.max_input_tokens)?;
        if embedding {
            validate_pooling(
                &verified.take("modules.json")?,
                &verified.take("1_Pooling/config.json")?,
            )?;
        }
        let tokenizer = parse_tokenizer(&verified.take("tokenizer.json")?)?;
        let data = verified.take(onnx)?;
        let builder = Session::builder(environment()?)
            .map_err(|_| ArtifactError::LoadFailed)?
            .with_intra_threads(threads)
            .map_err(|_| ArtifactError::LoadFailed)?;
        startup_line!("Lens {stage} model threads {threads}");
        #[cfg(feature = "cuda")]
        let builder = if device == Device::Cuda {
            builder
                .with_execution_providers([ort::ep::CUDA::default().build().error_on_failure()])
                .map_err(|_| ArtifactError::LoadFailed)?
        } else {
            builder
        };
        let mut builder = builder;
        let model = builder
            .commit_from_memory(&data)
            .map_err(|_| ArtifactError::LoadFailed)?;
        let pad = batch_pad(
            device,
            embedding,
            model.inputs().iter().map(|v| v.dtype()),
            model.outputs().iter().map(|v| v.dtype()),
            &config,
            &tokenizer,
        );
        let model = Mutex::new(model);
        let pad = match pad.and_then(|id| {
            batch::probe(&model, &tokenizer, embedding, id, limits)?;
            Ok(id)
        }) {
            Ok(id) => {
                startup_line!(
                    "Lens {stage} batching enabled ({} positions per call)",
                    limits.max_call_tokens
                );
                Some(id)
            }
            Err(reason) => {
                startup_line!("Lens {stage} uses one row per model call ({reason})");
                None
            }
        };
        Ok(Self {
            pad,
            turns: turns::Turns::default(),
            identity: ServedIdentity {
                model: verified.served_model,
                backend: "gte",
                retrieval_model: true,
                dimensions: if embedding { Some(768) } else { None },
                manifest_sha256: Some(verified.manifest_sha256),
            },
            tokenizer,
            model,
        })
    }
    fn encode(&self, query: &str, doc: Option<&str>) -> Result<Vec<i64>, BackendError> {
        let encoding = match doc {
            Some(doc) => self.tokenizer.encode((query, doc), true),
            None => self.tokenizer.encode(query, true),
        }
        .map_err(|_| BackendError::Unavailable)?;
        let mut ids = Vec::new();
        ids.try_reserve_exact(encoding.get_ids().len())
            .map_err(|_| BackendError::Unavailable)?;
        ids.extend(encoding.get_ids().iter().map(|&x| i64::from(x)));
        Ok(ids)
    }
}
impl EmbeddingBackend for Gte {
    fn identity(&self) -> &ServedIdentity {
        &self.identity
    }
    fn count_tokens(&self, input: &str) -> usize {
        self.encode(input, None).map_or(usize::MAX, |v| v.len())
    }
    fn embed(&self, inputs: &[String]) -> Result<Vec<Vec<f32>>, BackendError> {
        self.vectors(inputs, None)
    }
    fn prepare_inputs(
        &self,
        inputs: &[String],
        limits: &crate::Limits,
    ) -> Result<crate::backend::Prepared, crate::Refusal> {
        batch::prepare(inputs, limits, |input| self.encode(input, None))
    }
    fn embed_request(
        &self,
        _inputs: &[String],
        prepared: crate::backend::Prepared,
        caller: &Weak<()>,
        metrics: &Metrics,
        limit: usize,
    ) -> Result<Vec<Vec<f32>>, BackendError> {
        batch::execute(
            &self.model,
            self.pad,
            &prepared.rows,
            Some(Request {
                turns: Some(&self.turns),
                caller,
                metrics,
                limit,
            }),
        )
    }
}
impl RerankingBackend for Gte {
    fn identity(&self) -> &ServedIdentity {
        &self.identity
    }
    fn count_pair_tokens(&self, q: &str, d: &str) -> usize {
        self.encode(q, Some(d)).map_or(usize::MAX, |v| v.len())
    }
    fn score(&self, q: &str, docs: &[String]) -> Result<Vec<f32>, BackendError> {
        self.scores(q, docs, None)
    }
    fn prepare_pairs(
        &self,
        q: &str,
        docs: &[String],
        limits: &crate::Limits,
    ) -> Result<crate::backend::Prepared, crate::Refusal> {
        batch::prepare(docs, limits, |doc| self.encode(q, Some(doc)))
    }
    fn score_request(
        &self,
        _q: &str,
        _docs: &[String],
        prepared: crate::backend::Prepared,
        caller: &Weak<()>,
        metrics: &Metrics,
        limit: usize,
    ) -> Result<Vec<f32>, BackendError> {
        batch::execute(
            &self.model,
            self.pad,
            &prepared.rows,
            Some(Request {
                turns: Some(&self.turns),
                caller,
                metrics,
                limit,
            }),
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const WORDS: [&str; 12] = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"];

    /// A word-level tokenizer with BERT-style pair framing: ids 0-2 are
    /// `[UNK]`, `[CLS]` and `[SEP]`, then the words `a` to `l`.
    fn toy_tokenizer_json(truncation: &str) -> String {
        let vocab: Vec<String> = ["[UNK]", "[CLS]", "[SEP]"]
            .iter()
            .chain(WORDS.iter())
            .enumerate()
            .map(|(id, token)| format!("{token:?}:{id}"))
            .collect();
        format!(
            r#"{{"version":"1.0","truncation":{truncation},"padding":null,"added_tokens":[],"normalizer":null,"pre_tokenizer":{{"type":"WhitespaceSplit"}},"post_processor":{{"type":"TemplateProcessing","single":[{{"SpecialToken":{{"id":"[CLS]","type_id":0}}}},{{"Sequence":{{"id":"A","type_id":0}}}},{{"SpecialToken":{{"id":"[SEP]","type_id":0}}}}],"pair":[{{"SpecialToken":{{"id":"[CLS]","type_id":0}}}},{{"Sequence":{{"id":"A","type_id":0}}}},{{"SpecialToken":{{"id":"[SEP]","type_id":0}}}},{{"Sequence":{{"id":"B","type_id":1}}}},{{"SpecialToken":{{"id":"[SEP]","type_id":1}}}}],"special_tokens":{{"[CLS]":{{"id":"[CLS]","ids":[1],"tokens":["[CLS]"]}},"[SEP]":{{"id":"[SEP]","ids":[2],"tokens":["[SEP]"]}}}}}},"decoder":null,"model":{{"type":"WordLevel","vocab":{{{}}},"unk_token":"[UNK]"}}}}"#,
            vocab.join(",")
        )
    }

    #[test]
    fn pair_tokenization_preserves_all_tokens_and_strips_padding() {
        let tokenizer = parse_tokenizer(toy_tokenizer_json("null").as_bytes()).unwrap();
        let doc = WORDS.join(" ");
        let encoding = tokenizer.encode(("a b", doc.as_str()), true).unwrap();
        assert_eq!(encoding.get_ids().len(), 17);
        let limits = crate::config::Limits {
            max_input_tokens: 8,
            ..Default::default()
        };
        assert_eq!(
            crate::check_tokens(&[encoding.get_ids().len()], &limits),
            Err((axum::http::StatusCode::PAYLOAD_TOO_LARGE, "input_too_long"))
        );
        let single = tokenizer.encode(doc.as_str(), true).unwrap();
        assert_eq!(
            crate::check_tokens(&[single.get_ids().len()], &limits),
            Err((axum::http::StatusCode::PAYLOAD_TOO_LARGE, "input_too_long"))
        );
        assert_eq!(
            tokenizer.encode(("a", "b"), true).unwrap().get_ids().len(),
            5
        );
        assert!(parse_tokenizer(b"invalid").is_err());
    }

    #[test]
    fn batches_require_a_compatible_graph_and_vocabulary() {
        use ort::value::{
            TensorElementType::{Float32, Int64},
            ValueType,
        };
        let tokenizer = parse_tokenizer(toy_tokenizer_json("null").as_bytes()).unwrap();
        let tensor = |ty, shape: &[i64]| ValueType::Tensor {
            ty,
            shape: shape.into(),
            dimension_symbols: (0..shape.len()).map(|_| String::new()).collect(),
        };
        let ids = tensor(Int64, &[-1, -1]);
        let fixed = tensor(Int64, &[-1, 512]);
        let out = tensor(Float32, &[-1, -1, 768]);
        let config = br#"{"pad_token_id":0}"#;
        let check = |device, second: &ValueType, outputs: &[&ValueType], cfg: &[u8]| {
            batch_pad(
                device,
                true,
                [&ids, second].into_iter(),
                outputs.iter().copied(),
                cfg,
                &tokenizer,
            )
        };
        assert_eq!(check(Device::Cuda, &ids, &[&out], config), Ok(0));
        assert!(check(Device::Cpu, &ids, &[&out], config).is_err());
        assert!(check(Device::Cuda, &fixed, &[&out], config).is_err());
        assert!(check(Device::Cuda, &ids, &[&out, &out], config).is_err());
        assert!(check(Device::Cuda, &ids, &[&ids], config).is_err());
        assert!(check(Device::Cuda, &ids, &[&out], br#"{"pad_token_id":999}"#).is_err());
    }

    #[test]
    fn refuses_an_unpinned_manifest_before_loading() {
        let result = Gte::load(
            Path::new("not-used"),
            &[0; 32],
            &crate::Limits::default(),
            1,
            true,
            Device::Cpu,
        );
        assert!(matches!(
            result,
            Err(ArtifactError::ManifestProfileMismatch)
        ));
    }

    #[test]
    fn positions_are_required_and_bound_the_limit() {
        assert!(validate_config(br#"{"max_position_embeddings":8192}"#, 512).is_ok());
        assert!(validate_config(br#"{"max_position_embeddings":8192}"#, 8193).is_err());
        assert!(validate_config(br#"{"max_position_embeddings":8192}"#, 2).is_err());
        assert!(validate_config(b"{}", 1).is_err());
    }
    #[test]
    fn pooling_requires_cls_and_768_dimensions() {
        let m = br#"[{"path":"1_Pooling","type":"sentence_transformers.models.Pooling"}]"#;
        let p=br#"{"word_embedding_dimension":768,"pooling_mode_cls_token":true,"pooling_mode_mean_tokens":false,"pooling_mode_max_tokens":false,"pooling_mode_mean_sqrt_len_tokens":false,"pooling_mode_weightedmean_tokens":false,"pooling_mode_lasttoken":false}"#;
        assert!(validate_pooling(m, p).is_ok());
        assert!(validate_pooling(b"[]", p).is_err());
    }
    #[test]
    #[ignore = "requires pinned FP16 ONNX bundles and ONNX Runtime"]
    fn real_f16_outputs_are_f32_on_cpu() {
        let root = std::path::PathBuf::from(std::env::var_os("LENS_GTE_F16_TEST_DIR").unwrap());
        for (name, embedding) in [
            ("gte-modernbert-base-f16", true),
            ("gte-reranker-modernbert-base-f16", false),
        ] {
            let directory = root.join(name);
            let tokenizer =
                parse_tokenizer(&std::fs::read(directory.join("tokenizer.json")).unwrap()).unwrap();
            let mut builder = Session::builder(environment().unwrap()).unwrap();
            let model = builder.commit_from_file(directory.join(FP16)).unwrap();
            let gte = Gte {
                identity: ServedIdentity {
                    model: name.into(),
                    backend: "gte",
                    retrieval_model: true,
                    dimensions: if embedding { Some(768) } else { None },
                    manifest_sha256: None,
                },
                tokenizer,
                pad: None,
                turns: turns::Turns::default(),
                model: Mutex::new(model),
            };
            let config = std::fs::read(directory.join("config.json")).unwrap();
            let session = gte.model.lock().unwrap();
            let pad = batch_pad(
                Device::Cuda,
                embedding,
                session.inputs().iter().map(|v| v.dtype()),
                session.outputs().iter().map(|v| v.dtype()),
                &config,
                &gte.tokenizer,
            )
            .unwrap();
            drop(session);
            batch::probe(
                &gte.model,
                &gte.tokenizer,
                embedding,
                pad,
                &crate::Limits::default(),
            )
            .unwrap();
            if embedding {
                let vector = gte
                    .embed(&["A synthetic public search query.".into()])
                    .unwrap();
                let expected: Vec<f32> = serde_json::from_str(include_str!(
                    "../tests/fixtures/gte-embedding-reference.json"
                ))
                .unwrap();
                assert!(
                    vector[0]
                        .iter()
                        .zip(expected)
                        .map(|(a, b)| a * b)
                        .sum::<f32>()
                        > 0.999
                );
            } else {
                let score = gte
                    .score(
                        "how to implement quick sort in python?",
                        &["Introduction of quick sort".into()],
                    )
                    .unwrap()[0];
                assert!((score - 2.46121).abs() < 0.02, "{score}");
            }
        }
    }
    #[test]
    #[ignore = "requires the pinned public ONNX models"]
    fn real_models_match_onnx_runtime_reference() {
        let root = std::path::PathBuf::from(
            std::env::var_os("LENS_GTE_TEST_DIR").expect("LENS_GTE_TEST_DIR"),
        );
        let embedding = root.join("gte-embedding");
        let reranker = root.join("gte-reranker");
        let manifest = std::fs::read(embedding.join("lens-manifest.json")).unwrap();
        let model = Gte::load(
            &embedding,
            &manifest::sha256(&manifest),
            &crate::Limits::default(),
            1,
            true,
            Device::Cpu,
        )
        .unwrap();
        let vectors = model
            .embed(&["A synthetic public search query.".into()])
            .unwrap();
        let expected: Vec<f32> = serde_json::from_str(include_str!(
            "../tests/fixtures/gte-embedding-reference.json"
        ))
        .unwrap();
        assert_eq!(expected.len(), 768);
        let cosine: f32 = vectors[0].iter().zip(expected).map(|(v, e)| v * e).sum();
        assert!(cosine > 0.95, "INT8/FP32 cosine {cosine}");
        assert!((vectors[0].iter().map(|v| v * v).sum::<f32>() - 1.0).abs() < 1e-5);
        drop(model);
        let manifest = std::fs::read(reranker.join("lens-manifest.json")).unwrap();
        let model = Gte::load(
            &reranker,
            &manifest::sha256(&manifest),
            &crate::Limits::default(),
            1,
            false,
            Device::Cpu,
        )
        .unwrap();
        let score = model
            .score(
                "how to implement quick sort in python?",
                &["Introduction of quick sort".into()],
            )
            .unwrap()[0];
        // The pinned INT8 graph uses architecture-specific quantized kernels.
        // These references were recorded independently with ONNX Runtime
        // 1.31.0 on x86_64 and emulated Linux aarch64, respectively.
        let expected_score = if cfg!(target_arch = "aarch64") {
            2.4396787
        } else {
            2.2028797
        };
        assert!((score - expected_score).abs() < 0.02, "{score}");
    }
}
