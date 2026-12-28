pub mod bundle;
pub mod generated;
pub mod host;
pub mod palette;
pub mod sys;

pub use bundle::{UiBundle, UiContext};
pub use generated::{
    UiAnchoredPopoverConfig, UiCanvas as UiCanvasFacade, UiCanvasCanvasScope,
    UiCore as UiCoreFacade, UiCoreColumnScope, UiCoreIdScope, UiCoreOverlayDrawerScope,
    UiCorePanelScope, UiCoreRowScope, UiCoreScrollAreaScope, UiLists as UiListsFacade,
    UiListsColumnCellScope, UiListsItemScope, UiListsListScope, UiListsPinnedGutterScope,
    UiListsScrollableColumnCellScope, UiWidgets as UiWidgetsFacade,
    UiWidgetsCollapsibleHeaderScope, UiWidgetsContextMenuScope, UiWidgetsPopoverScope,
    UiWidgetsSubmenuScope,
};
pub use palette::{AMBER_PALETTE, DARK_PALETTE};
pub use sys::{
    RawStr, UiAxisLine, UiCanvas, UiCanvasConfig, UiCanvasInput, UiCanvasMod, UiCheckboxResult,
    UiCollapsibleResult, UiColumnCell, UiContainerConfig, UiCore, UiDrawerEdge, UiDropdownConfig,
    UiDropdownOptions, UiDropdownResult, UiFilePickerResult, UiFilePickerStatus, UiFontRole,
    UiLayoutDirection, UiListConfig, UiListHorizontalConfig, UiListHorizontalOpenConfig,
    UiListHorizontalViewport, UiListOpenConfig, UiListRange, UiListRowGutterSignal,
    UiListRowSignal, UiListRowStyle, UiListScrollCommand, UiListScrollKind, UiListViewport,
    UiLists, UiOverlayDrawerConfig, UiPalette, UiPanelConfig, UiPoint, UiPopoverConfig, UiRect,
    UiRgbaImageDesc, UiScrollAreaConfig, UiSignal, UiSizeMode, UiSliderFloatConfig,
    UiSliderFloatResult, UiSliderIntConfig, UiSliderIntResult, UiStroke, UiTextConfig,
    UiTextInputConfig, UiTextInputOptions, UiTextInputResult, UiWidgets,
};

/// # Safety
/// `Self` must be a `#[repr(C)]` vtable struct whose layout matches the host service published
/// under `Self::SERVICE_NAME`.
pub unsafe trait ServiceVtable: 'static {
    const SERVICE_NAME: &'static core::ffi::CStr;
}

macro_rules! impl_api_service {
    ($raw:path, $facade:ident) => {
        // SAFETY: `$raw` is generated from its `.def` IDL matching
        // `<$raw as ServiceVtable>::SERVICE_NAME`, and `$facade<'a>` is `!Send + !Sync`
        // (borrowing `$raw` which holds `*mut c_void`) and invokes host slots synchronously and
        // non-reentrantly during `'a`.
        unsafe impl retrovert_view_api::Service for $raw {
            type Raw = $raw;
            type Facade<'a> = $facade<'a>;

            const SERVICE_NAME: &'static core::ffi::CStr = <$raw as ServiceVtable>::SERVICE_NAME;

            unsafe fn from_raw<'a>(raw: &'a Self::Raw) -> Self::Facade<'a> {
                // SAFETY: `Service::from_raw` guarantees `raw` is valid for `'a` on the UI thread.
                unsafe { $facade::from_raw(raw) }
            }
        }
    };
}

impl_api_service!(sys::UiCore, UiCoreFacade);
impl_api_service!(sys::UiCanvas, UiCanvasFacade);
impl_api_service!(sys::UiLists, UiListsFacade);
impl_api_service!(sys::UiWidgets, UiWidgetsFacade);
