use crate::bluetooth::aacp::AACPManager;
use crate::media_controller::MediaController;
use std::sync::Arc;
use tokio::sync::Mutex;

pub struct DeviceManagers {
    aacp: Option<Arc<AACPManager>>,
    media: Option<Arc<Mutex<MediaController>>>,
}

impl DeviceManagers {
    /// Reserve a HashMap slot before async init starts so concurrent
    /// connection events can detect the in-progress claim.
    pub fn placeholder() -> Self {
        Self {
            aacp: None,
            media: None,
        }
    }

    pub fn with_aacp(aacp: AACPManager) -> Self {
        Self {
            aacp: Some(Arc::new(aacp)),
            media: None,
        }
    }

    pub fn set_aacp(&mut self, manager: AACPManager) {
        self.aacp = Some(Arc::new(manager));
    }

    pub fn get_aacp(&self) -> Option<Arc<AACPManager>> {
        self.aacp.clone()
    }

    /// The audio-routing half of the session: profile switches, default
    /// sink/source and the microphone toggle.
    pub fn set_media(&mut self, media: Arc<Mutex<MediaController>>) {
        self.media = Some(media);
    }

    pub fn get_media(&self) -> Option<Arc<Mutex<MediaController>>> {
        self.media.clone()
    }
}
