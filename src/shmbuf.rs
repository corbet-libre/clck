//! At most two `wl_shm` buffers per surface.
//!
//! A surface keeps its buffers and reuses one the compositor has released. A new one is made only
//! while the surface has fewer than [`MAX_BUFFERS`] of its size; a draw that finds both still held
//! is skipped, and the next repaint (the 1 s tick, the next frame) draws the newest content into
//! whichever was released by then.
//!
//! Why: a fresh buffer per draw is freed only when the compositor releases it. A compositor that
//! stops releasing (stopped, stalled under memory pressure, waiting on the GPU) let every draw take
//! a new surface-sized slot, the pool doubled to hold them, and a pool's memfd never shrinks: one
//! `clck kioskd` held 10.65 GiB of shared memory on srv (OOM of 2026-12-08). With this bound the
//! pool holds at most two buffers per surface whatever the compositor does.

use smithay_client_toolkit::shm::slot::{Buffer, SlotPool};
use wayland_client::protocol::wl_shm;

/// Buffers per surface: one the compositor shows, one to draw the next frame into.
pub(crate) const MAX_BUFFERS: usize = 2;

/// The buffers of one surface.
#[derive(Default)]
pub(crate) struct SurfaceBuffers {
    bufs: Vec<Buffer>,
}

impl SurfaceBuffers {
    /// A `w`x`h` ARGB buffer the compositor is not reading, with its canvas: a released one is
    /// reused, a new one is made while fewer than [`MAX_BUFFERS`] exist. Buffers of another size
    /// are dropped (the compositor destroys a held one on its release). `None` while every buffer
    /// is still held, or when the pool cannot grow.
    pub(crate) fn acquire<'p>(
        &mut self,
        pool: &'p mut SlotPool,
        w: u32,
        h: u32,
    ) -> Option<(&Buffer, &'p mut [u8])> {
        let stride = i32::try_from(w).ok()?.checked_mul(4)?;
        let height = i32::try_from(h).ok()?;
        self.bufs
            .retain(|b| b.stride() == stride && b.height() == height);
        let idx = match self
            .bufs
            .iter()
            .position(|b| !b.slot().has_active_buffers())
        {
            Some(i) => i,
            None if self.bufs.len() < MAX_BUFFERS => {
                let (b, _) = pool
                    .create_buffer(w as i32, height, stride, wl_shm::Format::Argb8888)
                    .ok()?;
                self.bufs.push(b);
                self.bufs.len() - 1
            }
            None => return None,
        };
        let b = &self.bufs[idx];
        let canvas = b.canvas(pool)?;
        Some((b, canvas))
    }
}
