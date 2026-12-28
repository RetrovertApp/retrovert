use retrovert_view_api::{ServiceHandle, Services, ViewSession};

use crate::{
    UiCanvas, UiCanvasFacade, UiCore, UiCoreFacade, UiLists, UiListsFacade, UiPalette, UiWidgets,
    UiWidgetsFacade,
};

#[derive(Clone, Copy, Debug)]
pub struct UiBundle {
    core: ServiceHandle<UiCore>,
    widgets: ServiceHandle<UiWidgets>,
    lists: ServiceHandle<UiLists>,
    canvas: ServiceHandle<UiCanvas>,
}

impl UiBundle {
    #[must_use]
    pub fn from_services(services: &Services<'_>) -> Option<Self> {
        Some(Self {
            core: services.get::<UiCore>()?,
            widgets: services.get::<UiWidgets>()?,
            lists: services.get::<UiLists>()?,
            canvas: services.get::<UiCanvas>()?,
        })
    }

    #[must_use]
    pub fn borrow<'s>(&self, session: &'s ViewSession<'_>) -> UiContext<'s> {
        UiContext::new(
            session.service(&self.core),
            session.service(&self.widgets),
            session.service(&self.lists),
            session.service(&self.canvas),
        )
    }
}

#[derive(Clone, Copy)]
pub struct UiContext<'a> {
    pub core: UiCoreFacade<'a>,
    pub widgets: UiWidgetsFacade<'a>,
    pub lists: UiListsFacade<'a>,
    pub canvas: UiCanvasFacade<'a>,
    pub palette: UiPalette,
}

impl<'a> UiContext<'a> {
    #[must_use]
    pub fn new(
        core: UiCoreFacade<'a>,
        widgets: UiWidgetsFacade<'a>,
        lists: UiListsFacade<'a>,
        canvas: UiCanvasFacade<'a>,
    ) -> Self {
        let palette = core.palette();
        Self {
            core,
            widgets,
            lists,
            canvas,
            palette,
        }
    }
}
