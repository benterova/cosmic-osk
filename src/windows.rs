// SPDX-License-Identifier: GPL-3.0-only

//! Follows which windows have the focus.
//!
//! The compositor only reports text fields that are enabled or disabled, not that the focus left
//! for a window without one, or for the lock screen. Windows lose their activated state in both
//! cases.

use cosmic::{
    cctk::{
        self,
        cosmic_protocols::toplevel_info::v1::client::zcosmic_toplevel_handle_v1::State,
        sctk::{
            self,
            registry::{ProvidesRegistryState, RegistryState},
        },
        toplevel_info::{ToplevelInfoHandler, ToplevelInfoState},
        wayland_client::{
            Connection, EventQueue, QueueHandle, backend::WaylandError,
            globals::registry_queue_init,
        },
        wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
    },
    iced::{
        futures::{self, SinkExt, channel::mpsc::Sender},
        stream,
    },
};
use std::{error::Error, io::ErrorKind};
use tokio::io::{Interest, unix::AsyncFd};

use crate::field;

/// A window that has the focus
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Window {
    pub id: String,
    pub app_id: String,
}

pub struct Windows {
    registry: RegistryState,
    info: ToplevelInfoState,
    /// What the text field reports at the moment
    pub pending: field::Pending,
}

impl Windows {
    fn activated(&self) -> Vec<Window> {
        let mut activated: Vec<Window> = self
            .info
            .toplevels()
            .filter(|info| info.state.contains(&State::Activated))
            .map(|info| Window {
                id: info.identifier.clone(),
                app_id: info.app_id.clone(),
            })
            .collect();
        activated.sort();
        activated
    }
}

/// Lists the windows that have the focus, at first and whenever that changes. Ends at once on a
/// compositor that does not tell. With `fields`, text fields are followed as well.
pub fn activated(fields: bool) -> impl futures::Stream<Item = Vec<Window>> {
    stream::channel(4, move |output: Sender<Vec<Window>>| async move {
        if let Err(err) = follow(output, fields).await {
            log::warn!("cannot follow the focus of windows: {err}");
        }
        field::stop();
    })
}

async fn follow(
    mut output: Sender<Vec<Window>>,
    fields: bool,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let (conn, mut queue, mut windows) =
        tokio::task::spawn_blocking(move || connect(fields)).await??;
    let fd = conn.backend().poll_fd().try_clone_to_owned()?;
    // SAFETY: an `OwnedFd` stays open and the same for as long as `AsyncFd` holds it
    let fd = unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE)? };
    let mut last = None;
    loop {
        queue.dispatch_pending(&mut windows)?;
        let activated = windows.activated();
        if last.as_ref() != Some(&activated) {
            log::debug!("windows with the focus: {activated:?}");
            output.send(activated.clone()).await?;
            last = Some(activated);
        }
        queue.flush()?;
        let mut ready = fd.readable().await?;
        let Some(guard) = queue.prepare_read() else {
            conn.backend().dispatch_inner_queue()?;
            continue;
        };
        match guard.read() {
            // More may be left
            Ok(1..) => {}
            Ok(0) => ready.clear_ready(),
            Err(WaylandError::Io(err)) if err.kind() == ErrorKind::WouldBlock => {
                ready.clear_ready();
            }
            Err(err) => return Err(err.into()),
        }
    }
}

type Connected = (Connection, EventQueue<Windows>, Windows);

fn connect(fields: bool) -> Result<Connected, Box<dyn Error + Send + Sync>> {
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init(&conn)?;
    let registry = RegistryState::new(&globals);
    let info = ToplevelInfoState::try_new(&registry, &queue.handle())
        .filter(|info| info.cosmic_toplevel_info.is_some())
        .ok_or("the compositor does not support it")?;
    let mut windows = Windows {
        registry,
        info,
        pending: field::Pending::default(),
    };
    if fields {
        field::listen(&globals, &queue.handle());
    }
    // The list of windows, then their states
    queue.roundtrip(&mut windows)?;
    queue.roundtrip(&mut windows)?;
    Ok((conn, queue, windows))
}

impl ProvidesRegistryState for Windows {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }

    sctk::registry_handlers!();
}

impl ToplevelInfoHandler for Windows {
    fn toplevel_info_state(&mut self) -> &mut ToplevelInfoState {
        &mut self.info
    }

    fn new_toplevel(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _toplevel: &ExtForeignToplevelHandleV1,
    ) {
    }

    fn update_toplevel(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _toplevel: &ExtForeignToplevelHandleV1,
    ) {
    }

    fn toplevel_closed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _toplevel: &ExtForeignToplevelHandleV1,
    ) {
    }
}

sctk::delegate_registry!(Windows);
cctk::delegate_toplevel_info!(Windows);
