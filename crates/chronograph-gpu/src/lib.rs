//! # Chronograph on the GPU
//!
//! Graph kernels for Chronograph snapshots on any GPU that [wgpu](https://wgpu.rs) drives —
//! Vulkan, DirectX 12 or Metal — and on software Vulkan implementations such as Mesa's
//! lavapipe. [`Gpu`] opens a device and compiles the kernels once. [`Gpu::upload`] copies a
//! snapshot's compressed adjacency
//! ([`compressed_adjacency`](chronograph_core::algorithms::compressed_adjacency), the cached
//! representation of the CPU library) to the device; the resulting [`GpuGraph`] runs any number
//! of kernels, each returning the same values in the same order as the CPU function:
//!
//! | GPU | CPU equivalent | Result |
//! |---|---|---|
//! | [`GpuGraph::bfs_levels`] | `algorithms::single_source_shortest_path_length(s, source, false, None)` | exact |
//! | [`GpuGraph::shortest_path_lengths`] | `algorithms::single_source_shortest_path_length(s, source, true, None)` | exact (32-bit bound checked) |
//! | [`GpuGraph::connected_components`] | `algorithms::connected_components` / `weakly_connected_components` | exact |
//! | [`GpuGraph::pagerank`] | `pagerank` | `f32` arithmetic, exact incoming sums |
//!
//! The same methods on [`Gpu`] upload and run in one call. Undirected graphs use both
//! directions of every edge, directed graphs their arcs (both directions for weak components).
//! The kernels use 32-bit indexes: a graph may have at most `2^32 - 2` nodes and `2^32 - 1`
//! adjacency entries and must fit the device's storage-buffer limits, and shortest paths need
//! every distance below `2^32 - 1` (checked from the weights before running);
//! [`GpuError::Unsupported`] reports anything else, and the CPU functions handle it.
//!
//! ```no_run
//! use chronograph_core::Graph;
//! use chronograph_gpu::Gpu;
//!
//! let mut g = Graph::undirected();
//! g.add_nodes(["a", "b", "c"])?;
//! g.add_edges([("a", "b", 2), ("b", "c", 3)])?;
//! let s = g.commit("v1");
//! let gpu = Gpu::new()?;
//! let graph = gpu.upload(&s)?;
//! assert_eq!(graph.shortest_path_lengths("a")?.last().unwrap().1, 5);
//! assert_eq!(graph.connected_components()?.len(), 1);
//! # Ok::<(), chronograph_gpu::GpuError>(())
//! ```
#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::fmt;
use std::sync::mpsc;
use std::sync::{Arc, OnceLock};

use chronograph_core::algorithms::{CompressedAdjacency, compressed_adjacency};
use chronograph_core::{Error, PageRankOptions, Snapshot};
use wgpu::util::DeviceExt;

const WORKGROUP: u32 = 256;
const MAX_GRID: u32 = 65_535;
const UNSEEN: u32 = u32::MAX;

/// Errors of GPU operations.
#[derive(Debug)]
#[non_exhaustive]
pub enum GpuError {
    /// No adapter (hardware or software) is available.
    NoAdapter(String),
    /// The device could not be created or failed while running.
    Device(String),
    /// The graph does not fit the 32-bit kernels or the device's limits.
    Unsupported(String),
    /// An error of the core library, for example an unknown node.
    Core(Error),
}

impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GpuError::NoAdapter(m) => write!(f, "no GPU adapter: {m}"),
            GpuError::Device(m) => write!(f, "GPU device error: {m}"),
            GpuError::Unsupported(m) => write!(f, "not supported on the GPU: {m}"),
            GpuError::Core(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for GpuError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            GpuError::Core(e) => Some(e),
            _ => None,
        }
    }
}

impl From<Error> for GpuError {
    fn from(e: Error) -> Self {
        GpuError::Core(e)
    }
}

/// Result type of this crate.
pub type Result<T, E = GpuError> = std::result::Result<T, E>;

/// The adapter a [`Gpu`] runs on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterSummary {
    /// Adapter name, for example the GPU model.
    pub name: String,
    /// Graphics API: `Vulkan`, `Dx12` or `Metal`.
    pub backend: String,
    /// `DiscreteGpu`, `IntegratedGpu`, `VirtualGpu`, `Cpu` (a software implementation) or `Other`.
    pub device_type: String,
    /// Driver name and version, when the backend reports them.
    pub driver: String,
}

/// Result of [`GpuGraph::pagerank`].
#[derive(Clone, Debug, PartialEq)]
pub struct GpuPageRank {
    /// `(node, score)` in ID order.
    pub scores: Vec<(Arc<str>, f64)>,
    /// Iterations run.
    pub iterations: u32,
    /// Whether an iteration changed the scores by at most the tolerance (L1, in `f32`).
    pub converged: bool,
    /// The L1 change of the last iteration (`f32` arithmetic).
    pub last_change: f64,
}

#[derive(Clone, Copy)]
enum Binding {
    Read,
    ReadWrite,
    Uniform,
}

struct Kernel {
    layout: wgpu::BindGroupLayout,
    pipelines: Vec<wgpu::ComputePipeline>,
}

/// A GPU device with the compiled kernels. `Send + Sync`: threads may share one device.
pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    limits: wgpu::Limits,
    info: AdapterSummary,
    max_grid: u32,
    bfs: Kernel,
    sssp: Kernel,
    components: Kernel,
    pagerank: Kernel,
}

impl fmt::Debug for Gpu {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gpu").field("adapter", &self.info).finish()
    }
}

fn groups_for(n: u32) -> u32 {
    n.div_ceil(WORKGROUP).max(1)
}

/// A two-dimensional grid of at least `groups` workgroups, at most `max` along x (65,535 in
/// WebGPU), so large graphs use several rows; spare workgroups find no vertex.
fn grid(groups: u32, max: u32) -> (u32, u32) {
    let x = groups.clamp(1, max);
    (x, groups.div_ceil(x))
}

fn offsets32(offsets: &[usize]) -> Result<Vec<u32>> {
    match offsets.last() {
        Some(&last) if last > u32::MAX as usize => Err(GpuError::Unsupported(format!(
            "{last} adjacency entries; the kernels index at most 2^32 - 1"
        ))),
        _ => Ok(offsets.iter().map(|&o| o as u32).collect()),
    }
}

impl Gpu {
    /// Opens the default adapter (the high-performance GPU when there are several; the
    /// `WGPU_BACKEND` and `WGPU_ADAPTER_NAME` environment variables select another) and compiles
    /// the kernels.
    pub fn new() -> Result<Gpu> {
        pollster::block_on(Self::open())
    }

    async fn open() -> Result<Gpu> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = wgpu::util::initialize_adapter_from_env_or_default(&instance, None)
            .await
            .map_err(|e| GpuError::NoAdapter(e.to_string()))?;
        let raw = adapter.get_info();
        let info = AdapterSummary {
            name: raw.name.clone(),
            backend: format!("{:?}", raw.backend),
            device_type: format!("{:?}", raw.device_type),
            driver: format!("{} {}", raw.driver, raw.driver_info)
                .trim()
                .to_string(),
        };
        let limits = adapter.limits();
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("chronograph-gpu"),
                required_limits: limits.clone(),
                ..Default::default()
            })
            .await
            .map_err(|e| GpuError::Device(e.to_string()))?;
        use Binding::{Read, ReadWrite, Uniform};
        let bfs = kernel(
            &device,
            "bfs",
            include_str!("shaders/bfs.wgsl"),
            &[Read, Read, ReadWrite, ReadWrite, Uniform],
            &["main"],
        );
        let sssp = kernel(
            &device,
            "sssp",
            include_str!("shaders/sssp.wgsl"),
            &[Read, Read, Read, ReadWrite, ReadWrite, ReadWrite, Uniform],
            &["main"],
        );
        let components = kernel(
            &device,
            "components",
            include_str!("shaders/components.wgsl"),
            &[Read, Read, ReadWrite, ReadWrite, Uniform],
            &["hook", "jump"],
        );
        let pagerank = kernel(
            &device,
            "pagerank",
            include_str!("shaders/pagerank.wgsl"),
            &[
                Read, Read, Read, ReadWrite, ReadWrite, ReadWrite, ReadWrite, Uniform,
            ],
            &["contributions", "reduce_dangling", "ranks", "reduce_change"],
        );
        Ok(Gpu {
            device,
            queue,
            limits,
            info,
            max_grid: MAX_GRID,
            bfs,
            sssp,
            components,
            pagerank,
        })
    }

    /// The adapter this device runs on.
    pub fn adapter(&self) -> &AdapterSummary {
        &self.info
    }

    /// Lowers the grid width limit so that small graphs exercise the two-dimensional grids
    /// that only graphs of more than 16,776,960 nodes need. For tests.
    #[doc(hidden)]
    pub fn set_grid_limit(&mut self, limit: u32) {
        self.max_grid = limit.clamp(1, MAX_GRID);
    }

    /// The vertex index that the kernels compute for each `[workgroup x, workgroup y, grid width,
    /// local index]`, so that places of grids too large to run can be checked. For tests.
    #[doc(hidden)]
    pub fn vertices_at(&self, places: &[[u32; 4]]) -> Result<Vec<u32>> {
        let kernel = kernel(
            &self.device,
            "vertices_at",
            "@group(0) @binding(0) var<storage, read> places: array<vec4<u32>>;
            @group(0) @binding(1) var<storage, read_write> vertices: array<u32>;
            @compute @workgroup_size(1)
            fn main(@builtin(workgroup_id) id: vec3<u32>) {
                let p = places[id.x];
                vertices[id.x] = vertex(vec3(p.xy, 0u), vec3(p.z, 1u, 1u), p.w);
            }",
            &[Binding::Read, Binding::ReadWrite],
            &["main"],
        );
        let vertices = self.storage("vertices", &vec![0u32; places.len()])?;
        let group = self.bind(&kernel, &[&self.storage("places", places)?, &vertices]);
        let mut encoder = self.encoder();
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&kernel.pipelines[0]);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(places.len() as u32, 1, 1);
        }
        self.queue.submit([encoder.finish()]);
        self.download(&vertices, places.len())
    }

    /// Prepares `snapshot` for the kernels: its compressed adjacency (built once per snapshot
    /// and shared with the CPU library) is copied to the device on first use by a kernel that
    /// needs it, then reused by every later call on the returned graph.
    pub fn upload(&self, snapshot: &Snapshot) -> Result<GpuGraph<'_>> {
        let csr = compressed_adjacency(snapshot);
        if csr.ids().len() >= UNSEEN as usize {
            return Err(GpuError::Unsupported(format!(
                "{} nodes; the kernels index at most 2^32 - 2",
                csr.ids().len()
            )));
        }
        Ok(GpuGraph {
            gpu: self,
            csr,
            out: OnceLock::new(),
            inc: OnceLock::new(),
            both: OnceLock::new(),
            weights: OnceLock::new(),
        })
    }

    /// Shorthand for `upload(snapshot)?.bfs_levels(source)`.
    pub fn bfs_levels(&self, snapshot: &Snapshot, source: &str) -> Result<Vec<(Arc<str>, u32)>> {
        self.upload(snapshot)?.bfs_levels(source)
    }

    /// Shorthand for `upload(snapshot)?.shortest_path_lengths(source)`.
    pub fn shortest_path_lengths(
        &self,
        snapshot: &Snapshot,
        source: &str,
    ) -> Result<Vec<(Arc<str>, u64)>> {
        self.upload(snapshot)?.shortest_path_lengths(source)
    }

    /// Shorthand for `upload(snapshot)?.connected_components()`.
    pub fn connected_components(&self, snapshot: &Snapshot) -> Result<Vec<Vec<Arc<str>>>> {
        self.upload(snapshot)?.connected_components()
    }

    /// Shorthand for `upload(snapshot)?.pagerank(options)`.
    pub fn pagerank(&self, snapshot: &Snapshot, options: PageRankOptions) -> Result<GpuPageRank> {
        self.upload(snapshot)?.pagerank(options)
    }

    fn check_size(&self, label: &str, bytes: u64) -> Result<()> {
        let limit = self
            .limits
            .max_storage_buffer_binding_size
            .min(self.limits.max_buffer_size);
        if bytes > limit {
            return Err(GpuError::Unsupported(format!(
                "the {label} buffer needs {bytes} bytes; this device binds at most {limit}"
            )));
        }
        Ok(())
    }

    /// A storage buffer holding `data` (at least one element, since empty bindings are invalid).
    fn storage<T: bytemuck::Pod>(&self, label: &str, data: &[T]) -> Result<wgpu::Buffer> {
        let fallback = [T::zeroed()];
        let data = if data.is_empty() { &fallback[..] } else { data };
        let bytes: &[u8] = bytemuck::cast_slice(data);
        self.check_size(label, bytes.len() as u64)?;
        Ok(self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytes,
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_SRC
                    | wgpu::BufferUsages::COPY_DST,
            }))
    }

    fn uniform(&self, label: &str, data: &[u32; 4]) -> wgpu::Buffer {
        self.device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytemuck::cast_slice(data),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            })
    }

    fn staging(&self, bytes: u64) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("staging"),
            size: bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn encoder(&self) -> wgpu::CommandEncoder {
        self.device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None })
    }

    fn bind(&self, kernel: &Kernel, buffers: &[&wgpu::Buffer]) -> wgpu::BindGroup {
        let entries: Vec<wgpu::BindGroupEntry> = buffers
            .iter()
            .enumerate()
            .map(|(i, b)| wgpu::BindGroupEntry {
                binding: i as u32,
                resource: b.as_entire_binding(),
            })
            .collect();
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &kernel.layout,
            entries: &entries,
        })
    }

    /// Maps a staging buffer and reads `count` 32-bit words.
    fn read_u32s(&self, staging: &wgpu::Buffer, count: usize) -> Result<Vec<u32>> {
        let slice = staging.slice(..(count as u64 * 4));
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| GpuError::Device(e.to_string()))?;
        rx.recv()
            .map_err(|e| GpuError::Device(e.to_string()))?
            .map_err(|e| GpuError::Device(e.to_string()))?;
        let view = slice
            .get_mapped_range()
            .map_err(|e| GpuError::Device(e.to_string()))?;
        let words = bytemuck::cast_slice::<u8, u32>(&view).to_vec();
        drop(view);
        staging.unmap();
        Ok(words)
    }

    /// Copies the first `count` words of a storage buffer back to the host.
    fn download(&self, buffer: &wgpu::Buffer, count: usize) -> Result<Vec<u32>> {
        let bytes = (count.max(1) * 4) as u64;
        let staging = self.staging(bytes);
        let mut encoder = self.encoder();
        encoder.copy_buffer_to_buffer(buffer, 0, &staging, 0, bytes);
        self.queue.submit([encoder.finish()]);
        let mut words = self.read_u32s(&staging, count.max(1))?;
        words.truncate(count);
        Ok(words)
    }

    /// Runs `dispatch` passes until the kernel reports no change (one 32-bit flag read back per
    /// round). `round` receives the round number before each submission.
    fn until_stable(
        &self,
        changed: &wgpu::Buffer,
        mut round: impl FnMut(u32, &mut wgpu::CommandEncoder),
    ) -> Result<()> {
        let staging = self.staging(4);
        // Every kernel strictly improves a value per productive round, so this cap is never
        // reached; it only bounds a defective kernel.
        for r in 0..UNSEEN - 1 {
            self.queue
                .write_buffer(changed, 0, bytemuck::cast_slice(&[0u32]));
            let mut encoder = self.encoder();
            round(r, &mut encoder);
            encoder.copy_buffer_to_buffer(changed, 0, &staging, 0, 4);
            self.queue.submit([encoder.finish()]);
            if self.read_u32s(&staging, 1)?[0] == 0 {
                return Ok(());
            }
        }
        Err(GpuError::Device("a kernel did not settle".into()))
    }
}

/// Adjacency rows on the device.
struct Rows {
    n: u32,
    offsets: wgpu::Buffer,
    targets: wgpu::Buffer,
}

/// A snapshot prepared for the GPU kernels (see [`Gpu::upload`]). Buffers are created on first
/// use and reused by later calls.
pub struct GpuGraph<'g> {
    gpu: &'g Gpu,
    csr: CompressedAdjacency,
    out: OnceLock<Rows>,
    inc: OnceLock<(Rows, wgpu::Buffer)>,
    both: OnceLock<Rows>,
    weights: OnceLock<wgpu::Buffer>,
}

impl fmt::Debug for GpuGraph<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GpuGraph")
            .field("nodes", &self.csr.ids().len())
            .field("directed", &self.csr.is_directed())
            .finish()
    }
}

/// `lock`'s value, created by `make` on first use (a failed `make` leaves it empty).
fn lazy<T>(lock: &OnceLock<T>, make: impl FnOnce() -> Result<T>) -> Result<&T> {
    if let Some(value) = lock.get() {
        return Ok(value);
    }
    let value = make()?;
    Ok(lock.get_or_init(|| value))
}

impl GpuGraph<'_> {
    /// The compressed adjacency the kernels run on.
    pub fn adjacency(&self) -> &CompressedAdjacency {
        &self.csr
    }

    fn n(&self) -> u32 {
        self.csr.ids().len() as u32
    }

    fn node(&self, id: &str) -> Result<u32> {
        self.csr
            .node_index(id)
            .map(|i| i as u32)
            .ok_or_else(|| GpuError::Core(Error::NodeNotFound(id.to_string())))
    }

    fn rows(&self, offsets: &[usize], targets: &[u32]) -> Result<Rows> {
        Ok(Rows {
            n: self.n(),
            offsets: self.gpu.storage("offsets", &offsets32(offsets)?)?,
            targets: self.gpu.storage("targets", targets)?,
        })
    }

    fn out_rows(&self) -> Result<&Rows> {
        lazy(&self.out, || {
            self.rows(self.csr.out_offsets(), self.csr.out_targets())
        })
    }

    /// Incoming rows and the out-degrees (for PageRank).
    fn in_rows(&self) -> Result<&(Rows, wgpu::Buffer)> {
        lazy(&self.inc, || {
            let rows = self.rows(self.csr.in_offsets(), self.csr.in_sources())?;
            let degrees: Vec<u32> = self
                .csr
                .out_offsets()
                .windows(2)
                .map(|w| (w[1] - w[0]) as u32)
                .collect();
            Ok((rows, self.gpu.storage("out_degree", &degrees)?))
        })
    }

    /// Rows listing both directions of every arc (the outgoing rows if undirected).
    fn both_rows(&self) -> Result<&Rows> {
        if !self.csr.is_directed() {
            return self.out_rows();
        }
        lazy(&self.both, || {
            let (oo, ot) = (self.csr.out_offsets(), self.csr.out_targets());
            let (io, is) = (self.csr.in_offsets(), self.csr.in_sources());
            let mut offsets = Vec::with_capacity(oo.len());
            let mut targets = Vec::with_capacity(ot.len() + is.len());
            offsets.push(0);
            for v in 0..self.csr.ids().len() {
                targets.extend_from_slice(&ot[oo[v]..oo[v + 1]]);
                targets.extend_from_slice(&is[io[v]..io[v + 1]]);
                offsets.push(targets.len());
            }
            self.rows(&offsets, &targets)
        })
    }

    /// The outgoing weights as 32-bit values, or `Unsupported` when a shortest distance could
    /// reach `2^32 - 1`.
    fn weights32(&self) -> Result<&wgpu::Buffer> {
        lazy(&self.weights, || {
            let weights = self.csr.out_weights();
            // A shortest distance is at most the total weight and at most (n - 1) times the
            // largest weight; one more largest weight bounds every `distance + weight` sum.
            let total: u128 = weights.iter().map(|&w| u128::from(w)).sum();
            let largest = weights.iter().copied().max().unwrap_or(0);
            let bound = total.min(u128::from(self.n().saturating_sub(1)) * u128::from(largest))
                + u128::from(largest);
            if bound >= u128::from(UNSEEN) {
                return Err(GpuError::Unsupported(format!(
                    "distances up to {bound} need more than 32 bits"
                )));
            }
            let narrow: Vec<u32> = weights.iter().map(|&w| w as u32).collect();
            self.gpu.storage("weights", &narrow)
        })
    }

    /// Hop counts from `source` to every node it reaches, in ID order (the source has 0).
    /// Follows arcs forward in directed graphs. Exact; `NodeNotFound` for an unknown source.
    pub fn bfs_levels(&self, source: &str) -> Result<Vec<(Arc<str>, u32)>> {
        let gpu = self.gpu;
        let src = self.node(source)?;
        let rows = self.out_rows()?;
        let n = rows.n;
        let mut levels = vec![UNSEEN; n as usize];
        levels[src as usize] = 0;
        let levels_buf = gpu.storage("levels", &levels)?;
        let changed = gpu.storage("changed", &[0u32])?;
        let params = gpu.uniform("params", &[n, 0, 0, 0]);
        let group = gpu.bind(
            &gpu.bfs,
            &[&rows.offsets, &rows.targets, &levels_buf, &changed, &params],
        );
        let (x, y) = grid(groups_for(n), gpu.max_grid);
        gpu.until_stable(&changed, |level, encoder| {
            gpu.queue
                .write_buffer(&params, 0, bytemuck::cast_slice(&[n, level, 0, 0]));
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&gpu.bfs.pipelines[0]);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(x, y, 1);
        })?;
        let levels = gpu.download(&levels_buf, n as usize)?;
        Ok(self
            .csr
            .ids()
            .iter()
            .zip(levels)
            .filter(|&(_, l)| l != UNSEEN)
            .map(|(id, l)| (id.clone(), l))
            .collect())
    }

    /// Shortest-path distances (sums of the exact integer weights) from `source` to every node
    /// it reaches, in ID order. Exact. `Unsupported` when a distance could reach `2^32 - 1`
    /// (checked from the weights before running); the CPU functions handle such graphs.
    pub fn shortest_path_lengths(&self, source: &str) -> Result<Vec<(Arc<str>, u64)>> {
        let gpu = self.gpu;
        let src = self.node(source)?;
        let weights = self.weights32()?;
        let rows = self.out_rows()?;
        let n = rows.n;
        let mut dist = vec![UNSEEN; n as usize];
        dist[src as usize] = 0;
        let mut frontier = vec![UNSEEN; n as usize];
        frontier[src as usize] = 0;
        let dist_buf = gpu.storage("dist", &dist)?;
        let frontier = gpu.storage("frontier", &frontier)?;
        let changed = gpu.storage("changed", &[0u32])?;
        let params = gpu.uniform("params", &[n, 0, 0, 0]);
        let group = gpu.bind(
            &gpu.sssp,
            &[
                &rows.offsets,
                &rows.targets,
                weights,
                &dist_buf,
                &frontier,
                &changed,
                &params,
            ],
        );
        let (x, y) = grid(groups_for(n), gpu.max_grid);
        gpu.until_stable(&changed, |round, encoder| {
            gpu.queue
                .write_buffer(&params, 0, bytemuck::cast_slice(&[n, round, 0, 0]));
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&gpu.sssp.pipelines[0]);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(x, y, 1);
        })?;
        let dist = gpu.download(&dist_buf, n as usize)?;
        Ok(self
            .csr
            .ids()
            .iter()
            .zip(dist)
            .filter(|&(_, d)| d != UNSEEN)
            .map(|(id, d)| (id.clone(), u64::from(d)))
            .collect())
    }

    /// Connected components (weak components of a directed graph), each sorted by ID, the
    /// components sorted by their sorted member lists — the order of the CPU functions. Exact.
    pub fn connected_components(&self) -> Result<Vec<Vec<Arc<str>>>> {
        let gpu = self.gpu;
        let n = self.n();
        if n == 0 {
            return Ok(Vec::new());
        }
        let rows = self.both_rows()?;
        let labels: Vec<u32> = (0..n).collect();
        let labels_buf = gpu.storage("labels", &labels)?;
        let changed = gpu.storage("changed", &[0u32])?;
        let params = gpu.uniform("params", &[n, 0, 0, 0]);
        let group = gpu.bind(
            &gpu.components,
            &[&rows.offsets, &rows.targets, &labels_buf, &changed, &params],
        );
        let (x, y) = grid(groups_for(n), gpu.max_grid);
        gpu.until_stable(&changed, |_, encoder| {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_bind_group(0, &group, &[]);
            pass.set_pipeline(&gpu.components.pipelines[0]);
            pass.dispatch_workgroups(x, y, 1);
            pass.set_pipeline(&gpu.components.pipelines[1]);
            pass.dispatch_workgroups(x, y, 1);
            pass.dispatch_workgroups(x, y, 1);
        })?;
        let labels = gpu.download(&labels_buf, n as usize)?;
        // Every label is its component's smallest index: grouping in index order yields sorted
        // components ordered by their first (smallest) member.
        let mut slot = vec![usize::MAX; n as usize];
        let mut out: Vec<Vec<Arc<str>>> = Vec::new();
        for (i, id) in self.csr.ids().iter().enumerate() {
            let root = labels[i] as usize;
            if slot[root] == usize::MAX {
                slot[root] = out.len();
                out.push(Vec::new());
            }
            out[slot[root]].push(id.clone());
        }
        Ok(out)
    }

    /// PageRank with the definition and stopping rule of `chronograph_core::pagerank`, computed
    /// in `f32`, except that each vertex sums its incoming contributions exactly (in 64-bit fixed
    /// point), so the accuracy does not degrade with the in-degree. The tests require scores
    /// within `1e-5` in L1 of the CPU's `f64` scores and observe about `2e-7` on random graphs
    /// and `4e-8` on a 20,000-arc star. Tolerances below about `1e-6` are therefore not reached,
    /// and the iterations then run to `max_iterations` (`converged` is false) unless `f32`
    /// reaches an exact fixed point. Same argument checks as the CPU function.
    pub fn pagerank(&self, options: PageRankOptions) -> Result<GpuPageRank> {
        let gpu = self.gpu;
        let d = options.damping;
        if !(d.is_finite() && (0.0..=1.0).contains(&d)) {
            return Err(
                Error::InvalidArgument(format!("damping must lie in [0, 1], got {d}")).into(),
            );
        }
        if !(options.tolerance.is_finite() && options.tolerance >= 0.0) {
            return Err(Error::InvalidArgument(format!(
                "tolerance must be finite and nonnegative, got {}",
                options.tolerance
            ))
            .into());
        }
        let n = self.n();
        if n == 0 {
            return Ok(GpuPageRank {
                scores: Vec::new(),
                iterations: 0,
                converged: true,
                last_change: 0.0,
            });
        }
        let (rows, degrees) = self.in_rows()?;
        let groups = groups_for(n);
        let zeros = vec![0.0f32; n as usize];
        let a = gpu.storage("rank a", &vec![1.0 / n as f32; n as usize])?;
        let b = gpu.storage("rank b", &zeros)?;
        let contrib = gpu.storage("contrib", &zeros)?;
        let partial = gpu.storage("partial", &vec![0.0f32; groups as usize + 2])?;
        let teleport = (1.0 - d) / f64::from(n);
        let params = gpu.uniform(
            "params",
            &[n, groups, (d as f32).to_bits(), (teleport as f32).to_bits()],
        );
        let k = &gpu.pagerank;
        let buffers = |rank: &wgpu::Buffer, next: &wgpu::Buffer| {
            gpu.bind(
                k,
                &[
                    &rows.offsets,
                    &rows.targets,
                    degrees,
                    rank,
                    next,
                    &contrib,
                    &partial,
                    &params,
                ],
            )
        };
        let (forward, backward) = (buffers(&a, &b), buffers(&b, &a));
        let staging = gpu.staging(4);
        let (x, y) = grid(groups, gpu.max_grid);
        let mut iterations = 0;
        let mut converged = false;
        let mut last_change = 0.0;
        while iterations < options.max_iterations {
            let group = if iterations % 2 == 0 {
                &forward
            } else {
                &backward
            };
            let mut encoder = gpu.encoder();
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                pass.set_bind_group(0, group, &[]);
                pass.set_pipeline(&k.pipelines[0]);
                pass.dispatch_workgroups(x, y, 1);
                pass.set_pipeline(&k.pipelines[1]);
                pass.dispatch_workgroups(1, 1, 1);
                pass.set_pipeline(&k.pipelines[2]);
                pass.dispatch_workgroups(x, y, 1);
                pass.set_pipeline(&k.pipelines[3]);
                pass.dispatch_workgroups(1, 1, 1);
            }
            encoder.copy_buffer_to_buffer(&partial, (u64::from(groups) + 1) * 4, &staging, 0, 4);
            gpu.queue.submit([encoder.finish()]);
            iterations += 1;
            let change = f64::from(f32::from_bits(gpu.read_u32s(&staging, 1)?[0]));
            last_change = change;
            if change <= options.tolerance {
                converged = true;
                break;
            }
        }
        let result = if iterations % 2 == 1 { &b } else { &a };
        let scores = gpu.download(result, n as usize)?;
        Ok(GpuPageRank {
            scores: self
                .csr
                .ids()
                .iter()
                .zip(scores)
                .map(|(id, bits)| (id.clone(), f64::from(f32::from_bits(bits))))
                .collect(),
            iterations,
            converged,
            last_change,
        })
    }
}

fn kernel(
    device: &wgpu::Device,
    label: &str,
    source: &str,
    bindings: &[Binding],
    entry_points: &[&str],
) -> Kernel {
    let entries: Vec<wgpu::BindGroupLayoutEntry> = bindings
        .iter()
        .enumerate()
        .map(|(i, b)| wgpu::BindGroupLayoutEntry {
            binding: i as u32,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: match b {
                    Binding::Read => wgpu::BufferBindingType::Storage { read_only: true },
                    Binding::ReadWrite => wgpu::BufferBindingType::Storage { read_only: false },
                    Binding::Uniform => wgpu::BufferBindingType::Uniform,
                },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        })
        .collect();
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some(label),
        entries: &entries,
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &[Some(&layout)],
        ..Default::default()
    });
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(
            format!("{source}\n{}", include_str!("shaders/vertex.wgsl")).into(),
        ),
    });
    let pipelines = entry_points
        .iter()
        .map(|entry| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipeline_layout),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        })
        .collect();
    Kernel { layout, pipelines }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grids_cover_every_workgroup_with_rows_of_at_most_the_limit() {
        assert_eq!(grid(1, MAX_GRID), (1, 1));
        assert_eq!(grid(65_535, MAX_GRID), (65_535, 1));
        assert_eq!(grid(65_536, MAX_GRID), (65_535, 2));
        assert_eq!(grid(10, 3), (3, 4));
        assert_eq!(groups_for(0), 1);
        assert_eq!(groups_for(257), 2);
    }

    #[test]
    fn offsets_must_fit_32_bits() {
        assert_eq!(offsets32(&[0, 3, 5]).unwrap(), [0, 3, 5]);
        assert!(matches!(
            offsets32(&[0, u32::MAX as usize + 1]),
            Err(GpuError::Unsupported(_))
        ));
    }
}
