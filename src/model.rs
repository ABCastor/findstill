use crate::tokenizer::Tokenizer;
use anyhow::{Context, Result, ensure};
use candle_core::quantized::{GgmlDType, QMatMul, QStorage, QTensor};
use candle_core::{DType, Device, Module, Tensor};
use candle_nn::{LayerNorm, VarBuilder, layer_norm};
use lru::LruCache;
use memmap2::Mmap;
use std::{
    fs::File,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    time::Instant,
};
enum Linear {
    Float(candle_nn::Linear),
    Q8(QMatMul, Tensor),
}
impl Linear {
    fn new(w: Tensor, b: Option<Tensor>) -> Self {
        Self::Float(candle_nn::Linear::new(w, b))
    }
    fn forward(&self, x: &Tensor) -> candle_core::Result<Tensor> {
        match self {
            Self::Float(l) => l.forward(x),
            Self::Q8(w, b) => w.forward(x)?.broadcast_add(b),
        }
    }
}
type Packed<'a> = Option<&'a safetensors::SafeTensors<'a>>;
fn linear(input: usize, output: usize, v: VarBuilder, packed: Packed<'_>) -> Result<Linear> {
    if let Some(source) = packed {
        let tensor = source.tensor(&format!("{}.weight", v.prefix()))?;
        let buf = tensor.data();
        ensure!(
            tensor.dtype() == safetensors::Dtype::U8
                && buf.len() == output * input / 32 * 34
                && (buf.as_ptr() as usize).is_multiple_of(2),
            "Invalid Q8 weight"
        );
        let storage = QStorage::from_data(buf.into(), v.device(), GgmlDType::Q8_0)?;
        Ok(Linear::Q8(
            QMatMul::from_qtensor(QTensor::new(storage, (output, input))?)?,
            v.get(output, "bias")?,
        ))
    } else {
        Ok(Linear::Float(candle_nn::linear(input, output, v)?))
    }
}
pub const MODEL: &str = "google/siglip2-base-patch16-224";
pub const REV: &str = "75de2d55ec2d0b4efc50b3e9ad70dba96a7b2fa2";
const W: usize = 768;
pub fn cache(download: bool) -> Result<PathBuf> {
    let root = std::env::var_os("HF_HUB_CACHE")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::home_dir().unwrap().join(".cache/huggingface/hub"));
    let dir = root
        .join("models--google--siglip2-base-patch16-224/snapshots")
        .join(REV);
    for name in ["config.json", "model.safetensors", "tokenizer.json"] {
        let path = dir.join(name);
        if !path.is_file() {
            let offline = std::env::var("HF_HUB_OFFLINE")
                .is_ok_and(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "yes"));
            ensure!(
                download && !offline,
                "Pinned model missing in cache. Run prepare-model online."
            );
            std::fs::create_dir_all(&dir)?;
            let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
            reqwest::blocking::Client::builder()
                .https_only(true)
                .build()?
                .get(format!(
                    "https://huggingface.co/{MODEL}/resolve/{REV}/{name}"
                ))
                .send()?
                .error_for_status()?
                .copy_to(&mut tmp)?;
            tmp.persist(path)?;
        }
    }
    let cfg: serde_json::Value = serde_json::from_reader(File::open(dir.join("config.json"))?)?;
    ensure!(
        cfg["text_config"]["vocab_size"] == 256000,
        "Unexpected model configuration"
    );
    Ok(dir)
}
pub fn device_name() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if std::env::var("MEDIA_SEARCH_DEVICE").as_deref() != Ok("cpu") {
        return "metal";
    }
    "cpu"
}
fn device() -> Result<Device> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if std::env::var("MEDIA_SEARCH_DEVICE").as_deref() != Ok("cpu") {
        return Ok(Device::new_metal(0)?);
    }
    Ok(Device::Cpu)
}
struct Mlp(Linear, Linear);
impl Mlp {
    fn load(v: VarBuilder, packed: Packed<'_>) -> Result<Self> {
        Ok(Self(
            linear(W, 3072, v.pp("fc1"), packed)?,
            linear(3072, W, v.pp("fc2"), packed)?,
        ))
    }
    fn run(&self, x: &Tensor) -> Result<Tensor> {
        Ok(self.1.forward(&self.0.forward(x)?.gelu()?)?)
    }
}
fn attention(q: Tensor, k: Tensor, v: Tensor, out: &Linear) -> Result<Tensor> {
    let (b, n, _) = q.dims3()?;
    let heads = |x: Tensor| x.reshape((b, (), 12, 64))?.transpose(1, 2)?.contiguous();
    let s = (heads(q)?.matmul(&heads(k)?.t()?)? * 0.125)?;
    let a = candle_nn::ops::softmax_last_dim(&s)?
        .matmul(&heads(v)?)?
        .transpose(1, 2)?
        .contiguous()?
        .reshape((b, n, W))?;
    Ok(out.forward(&a)?)
}
struct Block {
    q: Linear,
    k: Linear,
    v: Linear,
    out: Linear,
    n1: LayerNorm,
    n2: LayerNorm,
    mlp: Mlp,
}
impl Block {
    fn load(v: VarBuilder, packed: Packed<'_>) -> Result<Self> {
        let proj = |key: &str| linear(W, W, v.pp("self_attn").pp(key), packed);
        Ok(Self {
            q: proj("q_proj")?,
            k: proj("k_proj")?,
            v: proj("v_proj")?,
            out: proj("out_proj")?,
            n1: layer_norm(W, 1e-6, v.pp("layer_norm1"))?,
            n2: layer_norm(W, 1e-6, v.pp("layer_norm2"))?,
            mlp: Mlp::load(v.pp("mlp"), packed)?,
        })
    }
    fn run(&self, x: Tensor) -> Result<Tensor> {
        let a = self.n1.forward(&x)?;
        let y = (x + attention(
            self.q.forward(&a)?,
            self.k.forward(&a)?,
            self.v.forward(&a)?,
            &self.out,
        )?)?;
        Ok((&y + self.mlp.run(&self.n2.forward(&y)?)?)?)
    }
}
struct Tower {
    pos: Tensor,
    layers: Vec<Block>,
    norm: LayerNorm,
}
impl Tower {
    fn load(v: VarBuilder, text: bool, packed: Packed<'_>) -> Result<Self> {
        Ok(Self {
            pos: v.get(
                (if text { 64 } else { 196 }, W),
                "embeddings.position_embedding.weight",
            )?,
            layers: (0..12)
                .map(|i| Block::load(v.pp(format!("encoder.layers.{i}")), packed))
                .collect::<Result<_>>()?,
            norm: layer_norm(
                W,
                1e-6,
                v.pp(if text {
                    "final_layer_norm"
                } else {
                    "post_layernorm"
                }),
            )?,
        })
    }
    fn run(&self, x: Tensor) -> Result<Tensor> {
        let mut y = x.broadcast_add(&self.pos)?;
        for l in &self.layers {
            y = l.run(y)?
        }
        Ok(self.norm.forward(&y)?)
    }
}
pub fn normalize(mut v: Vec<f32>) -> Vec<f32> {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-12);
    for x in &mut v {
        *x /= n
    }
    v
}
pub(crate) struct TokenRows {
    file: File,
    offset: u64,
    common: Vec<f32>,
}
impl TokenRows {
    pub(crate) fn new(file: File, offset: u64) -> Result<Self> {
        let mut common = vec![0.; 2 * W];
        file.read_exact_at(bytemuck::cast_slice_mut(&mut common), offset)?;
        Ok(Self {
            file,
            offset,
            common,
        })
    }
    pub(crate) fn lookup(&self, ids: &[u32]) -> Result<Vec<f32>> {
        let mut rows = vec![0.; ids.len() * W];
        let mut seen = std::collections::HashMap::new();
        for (i, &id) in ids.iter().enumerate() {
            ensure!(id < 256000);
            let start = i * W;
            if id < 2 {
                let p = id as usize * W;
                rows[start..start + W].copy_from_slice(&self.common[p..p + W]);
            } else if let Some(&p) = seen.get(&id) {
                rows.copy_within(p..p + W, start);
            } else {
                self.file.read_exact_at(
                    bytemuck::cast_slice_mut(&mut rows[start..start + W]),
                    self.offset + id as u64 * (W * 4) as u64,
                )?;
                seen.insert(id, start);
            }
        }
        Ok(rows)
    }
}
// Pack linear weights in blocks of 32 signed bytes and one half scale.
// Position embeddings, layer norms and biases retain full precision.
fn text_weights(home: &Path, source: &safetensors::SafeTensors<'_>) -> Result<Mmap> {
    let path = home.join("text-tower-q8_0.safetensors");
    if let Ok(file) = File::open(&path)
        && let Ok(map) = unsafe { Mmap::map(&file) }
        && let Ok((_, meta)) = safetensors::SafeTensors::read_metadata(&map)
        && meta
            .metadata()
            .as_ref()
            .and_then(|m| m.get("revision"))
            .is_some_and(|r| r == REV)
    {
        return Ok(map);
    }
    let scratch = std::env::var_os("FINDSTILL_READ_ONLY")
        .map(|_| tempfile::tempdir())
        .transpose()?;
    let home = scratch.as_ref().map_or(home, |d| d.path());
    let path = home.join("text-tower-q8_0.safetensors");
    crate::install::private_dir(home)?;
    let tmp = tempfile::NamedTempFile::new_in(home)?;
    let mut weights = vec![];
    for (name, t) in source.tensors() {
        if !name.starts_with("text_model.") || t.shape().len() != 2 || name.contains(".embeddings.")
        {
            continue;
        }
        ensure!(t.dtype() == safetensors::Dtype::F32);
        let x = Tensor::from_raw_buffer(t.data(), DType::F32, t.shape(), &Device::Cpu)?;
        let q = QTensor::quantize(&x, GgmlDType::Q8_0)?;
        weights.push((name, q.data()?.into_owned()));
    }
    ensure!(weights.len() == 73, "Unexpected text tower");
    let tensors = weights
        .iter()
        .map(|(name, data)| {
            Ok((
                name,
                safetensors::tensor::TensorView::new(
                    safetensors::Dtype::U8,
                    vec![data.len()],
                    data,
                )?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    safetensors::serialize_to_file(
        tensors,
        Some([("revision".into(), REV.into())].into()),
        tmp.path(),
    )?;
    tmp.as_file().sync_all()?;
    let file = tmp.persist(path)?;
    Ok(unsafe { Mmap::map(&file)? })
}
pub struct Text {
    tower: Tower,
    head: Linear,
    tok: Tokenizer,
    tokens: TokenRows,
}
impl Text {
    pub fn load() -> Result<Self> {
        let dir = cache(false)?;
        let d = device()?;
        let dtype = DType::F32;
        let path = dir.join("model.safetensors");
        // Cache files are immutable by revision. Downloads are installed by atomic rename.
        let file = File::open(&path)?;
        let map = unsafe { Mmap::map(&file)? };
        let st = safetensors::SafeTensors::deserialize(&map)?;
        let table = st.tensor("text_model.embeddings.token_embedding.weight")?;
        ensure!(table.shape() == [256000, W] && table.dtype() == safetensors::Dtype::F32);
        let offset = table.data().as_ptr() as usize - map.as_ptr() as usize;
        let home = crate::install::home();
        let tok = Tokenizer::load(&dir, &home)?;
        let weights = d.is_metal().then(|| text_weights(&home, &st)).transpose()?;
        let packed = weights
            .as_deref()
            .map(safetensors::SafeTensors::deserialize)
            .transpose()?;
        let v = VarBuilder::from_slice_safetensors(&map, dtype, &d)?.pp("text_model");
        Ok(Self {
            tower: Tower::load(v.clone(), true, packed.as_ref())?,
            head: linear(W, W, v.pp("head"), packed.as_ref())?,
            tok,
            tokens: TokenRows::new(file, offset as u64)?,
        })
    }
    pub fn ids(&self, q: &str) -> Result<Vec<u32>> {
        Ok(self.tok.ids(q))
    }
    pub fn encode(&self, q: &str) -> Result<Vec<f32>> {
        let rows = self.tokens.lookup(&self.ids(q)?)?;
        let x = Tensor::from_vec(rows, (1, 64, W), self.tower.pos.device())?
            .to_dtype(self.tower.pos.dtype())?;
        let last = self.tower.run(x)?.narrow(1, 63, 1)?.reshape((1, W))?;
        Ok(normalize(
            self.head
                .forward(&last)?
                .to_dtype(DType::F32)?
                .flatten_all()?
                .to_vec1()?,
        ))
    }
}
pub struct Vision {
    tower: Tower,
    patch: Linear,
    probe: Tensor,
    proj: Vec<Linear>,
    out: Linear,
    norm: LayerNorm,
    mlp: Mlp,
}
impl Vision {
    pub fn load(download: bool) -> Result<Self> {
        let path = cache(download)?.join("model.safetensors");
        let d = device()?;
        let dtype = if d.is_metal() { DType::F16 } else { DType::F32 };
        let v =
            unsafe { VarBuilder::from_mmaped_safetensors(&[path], dtype, &d)? }.pp("vision_model");
        let h = v.pp("head");
        let a = h.pp("attention");
        let w = a.get((3 * W, W), "in_proj_weight")?;
        let b = a.get(3 * W, "in_proj_bias")?;
        let mut proj = vec![];
        for i in 0..3 {
            proj.push(Linear::new(
                w.narrow(0, i * W, W)?.contiguous()?,
                Some(b.narrow(0, i * W, W)?.contiguous()?),
            ))
        }
        let p = v.pp("embeddings.patch_embedding");
        Ok(Self {
            tower: Tower::load(v, false, None)?,
            patch: Linear::new(
                p.get((W, 3, 16, 16), "weight")?.reshape((W, W))?,
                Some(p.get(W, "bias")?),
            ),
            probe: h.get((1, 1, W), "probe")?,
            proj,
            out: linear(W, W, a.pp("out_proj"), None)?,
            norm: layer_norm(W, 1e-6, h.pp("layernorm"))?,
            mlp: Mlp::load(h.pp("mlp"), None)?,
        })
    }
    pub fn images(&self, images: &[Vec<f32>]) -> Result<Vec<Vec<f32>>> {
        let b = images.len();
        let x = Tensor::from_vec(images.concat(), (b, 196, W), self.probe.device())?
            .to_dtype(self.probe.dtype())?;
        let y = self.tower.run(self.patch.forward(&x)?)?;
        let q = self.proj[0].forward(&self.probe)?.repeat((b, 1, 1))?;
        let z = attention(
            q,
            self.proj[1].forward(&y)?,
            self.proj[2].forward(&y)?,
            &self.out,
        )?;
        let pooled = (&z + self.mlp.run(&self.norm.forward(&z)?)?)?;
        Ok(pooled
            .reshape((b, W))?
            .to_dtype(DType::F32)?
            .to_vec2()?
            .into_iter()
            .map(normalize)
            .collect())
    }
}
pub fn decode(path: &Path) -> Result<image::DynamicImage> {
    use image::ImageDecoder;
    let mut decoder = image::ImageReader::open(path)?
        .with_guessed_format()?
        .into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut img = image::DynamicImage::from_decoder(decoder)?;
    img.apply_orientation(orientation);
    Ok(img)
}
pub fn pixels(path: &Path) -> Result<Vec<f32>> {
    let source = decode(path)?.to_rgb8();
    let horizontal = image::imageops::resize(
        &source,
        224,
        source.height(),
        image::imageops::FilterType::Triangle,
    );
    let im = image::imageops::resize(&horizontal, 224, 224, image::imageops::FilterType::Triangle);
    let mut v = vec![0.; 196 * W];
    for (x, y, p) in im.enumerate_pixels() {
        let (x, y) = (x as usize, y as usize);
        for c in 0..3 {
            v[(y / 16 * 14 + x / 16) * W + c * 256 + y % 16 * 16 + x % 16] =
                p[c] as f32 / 127.5 - 1.
        }
    }
    Ok(v)
}
// Tokio blocking workers outlive each query. Drain temporary Metal objects
// on the thread that creates them, including on early returns.
#[cfg(target_os = "macos")]
struct AutoreleasePool(*mut std::ffi::c_void);
#[cfg(target_os = "macos")]
#[link(name = "objc")]
unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> *mut std::ffi::c_void;
    fn objc_autoreleasePoolPop(pool: *mut std::ffi::c_void);
}
#[cfg(target_os = "macos")]
impl Drop for AutoreleasePool {
    fn drop(&mut self) {
        // The guard stays on the creating thread and owns exactly one push.
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}
pub struct QueryModel {
    model: Option<Text>,
    cache: LruCache<String, Vec<f32>>,
    last: Instant,
}
impl Default for QueryModel {
    fn default() -> Self {
        Self {
            model: None,
            cache: LruCache::new(256.try_into().unwrap()),
            last: Instant::now(),
        }
    }
}
impl QueryModel {
    pub fn loaded(&self) -> bool {
        self.model.is_some()
    }
    pub fn unload(&mut self, seconds: u64) -> bool {
        self.last.elapsed().as_secs() >= seconds && self.model.take().is_some()
    }
    pub fn query(&mut self, q: &str) -> Result<Vec<f32>> {
        if let Some(v) = self.cache.get(q) {
            self.last = Instant::now();
            return Ok(v.clone());
        }
        #[cfg(target_os = "macos")]
        let _pool = AutoreleasePool(unsafe { objc_autoreleasePoolPush() });
        if self.model.is_none() {
            self.model = Some(Text::load()?)
        }
        let result = self.model.as_ref().context("missing model")?.encode(q);
        self.last = Instant::now();
        let v = result?;
        self.cache.put(q.to_owned(), v.clone());
        Ok(v)
    }
}
pub fn parity(path: &Path) -> Result<serde_json::Value> {
    let j: serde_json::Value = serde_json::from_reader(File::open(path)?)?;
    let cosine = |v: Vec<f32>, target: &serde_json::Value| -> Result<f32> {
        let other: Vec<f32> = serde_json::from_value(target.clone())?;
        ensure!(v.len() == 768 && other.len() == 768);
        Ok(v.iter().zip(normalize(other)).map(|(x, y)| x * y).sum())
    };
    let mut t = QueryModel::default();
    let mut scores = vec![];
    for (q, refv) in j["text_vectors"].as_object().context("vectors")? {
        let vector = t.query(q)?;
        ensure!(
            serde_json::json!(t.model.as_ref().unwrap().ids(q)?) == j["full_tokens"][q],
            "token mismatch"
        );
        scores.push(cosine(vector, refv)?)
    }
    let repeated = j["text_vectors"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .context("empty reference")?;
    let start = Instant::now();
    for _ in 0..1000 {
        std::hint::black_box(t.query(repeated)?);
    }
    let cached_ns = start.elapsed().as_nanos() / 1000;
    drop(t);
    let v = Vision::load(false)?;
    let img = pixels(&path.with_file_name("synth_ref.png"))?;
    let image = cosine(v.images(&[img])?.remove(0), &j["image_vector"])?;
    ensure!(
        scores.len() == 5 && scores.iter().all(|s| *s >= 0.999) && image >= 0.999,
        "cosines {scores:?}, {image}"
    );
    Ok(
        serde_json::json!({"text":scores,"image":image,"tokens_match":true,"cached_embedding_mean_ns":cached_ns}),
    )
}
