use html::Error as DocumentError;
use std::sync::Arc;
use html::targets::{DocumentTarget, ResolvedDestination};
use html::{Document, ParsedDocumentSource};
use html::style::StylesheetCache;

use crate::{
    DocAnchor, DocumentUpdate, GlyphShaper, NavigationState, RendererCore, RendererEvent,
    RendererServices, RendererInitialConfig, RendererPreparation, ResourceProvider, ViewportState,
    load,
};
use html::resources::ImageLoader;
use html_view_navigate::{NavContext, NavView};

#[path = "nav/href.rs"]
mod href;
#[path = "nav/notes.rs"]
mod notes;
#[path = "nav/pending.rs"]
mod pending;
#[path = "nav/spine.rs"]
mod spine;
pub(crate) use pending::{NavigationRequest, PendingNavigation};

#[derive(Clone, Copy, PartialEq)]
pub(super) struct ColumnViewportRequest {
    available_width: f64,
    column_width: f64,
    column_count: u8,
    column_gap: f64,
}

impl RendererPreparation {
    fn document_update(&self) -> DocumentUpdate {
        let config = &self.config;
        let mut update = DocumentUpdate::default()
            .width(config.column_width.max(1.0))
            .height(None)
            .font_size(config.font_size.clamp(8.0, 64.0).round())
            .reader_overrides(config.style_overrides.clone())
            .image_sizing_policy(config.image_sizing_policy)
            .text_composition_policy(config.text_composition_policy)
            .note_flow(load::note_flow_for(config.note_display));
        if self.refresh_fonts {
            update = update.fonts_changed();
        }
        update
    }

    /// Restore a standalone document with current settings and a new destination.
    pub fn resume(
        self,
        nav_state: Option<&str>,
        initial_target: Option<&str>,
        config: RendererInitialConfig,
    ) -> Result<Self, DocumentError> {
        if self.document_uris.len() != 1 {
            return Err("document reuse requires a standalone document".into());
        }
        let Self {
            loaded,
            provider,
            document_uris,
            image_loader,
            font_revision,
            refresh_fonts,
            ..
        } = self;
        let mut prepared = Self::prepare_with(
            provider,
            document_uris,
            0,
            nav_state,
            initial_target,
            config,
            |_, _| Ok(loaded),
        )?;
        prepared.image_loader = image_loader;
        prepared.font_revision = font_revision;
        prepared.refresh_fonts = refresh_fonts;
        Ok(prepared)
    }

    /// Supply image I/O separately from the synchronous text provider.
    pub fn with_image_loader(mut self, loader: Arc<dyn ImageLoader>) -> Self {
        self.image_loader = Some(loader);
        self
    }

    pub fn from_provider_with_nav(
        provider: Arc<dyn ResourceProvider>,
        document_uris: Vec<String>,
        start_index: usize,
        nav_state: Option<&str>,
        config: RendererInitialConfig,
    ) -> Result<Self, DocumentError> {
        Self::from_provider_with_nav_and_target(
            provider,
            document_uris,
            start_index,
            nav_state,
            None,
            config,
        )
    }

    pub fn from_provider_with_nav_and_target(
        provider: Arc<dyn ResourceProvider>,
        document_uris: Vec<String>,
        start_index: usize,
        nav_state: Option<&str>,
        initial_target: Option<&str>,
        config: RendererInitialConfig,
    ) -> Result<Self, DocumentError> {
        let source_provider = provider.clone();
        Self::prepare_with(
            provider,
            document_uris,
            start_index,
            nav_state,
            initial_target,
            config,
            move |uri, settings| {
                load::prepare_document_with_settings(source_provider, uri, settings)
            },
        )
    }

    /// Prepare a standalone document using its already inspected DOM and shared CSS.
    pub fn from_parsed_document(
        provider: Arc<dyn ResourceProvider>,
        uri: String,
        source: ParsedDocumentSource,
        stylesheet_cache: StylesheetCache,
        nav_state: Option<&str>,
        initial_target: Option<&str>,
        config: RendererInitialConfig,
    ) -> Result<Self, DocumentError> {
        let source_provider = provider.clone();
        Self::prepare_with(
            provider,
            vec![uri],
            0,
            nav_state,
            initial_target,
            config,
            move |uri, settings| {
                let mut options = settings.into_options()?;
                options.stylesheet_cache = Some(stylesheet_cache);
                Document::prepare_parsed(source_provider, uri, source, options)

            },
        )
    }

    fn prepare_with(
        provider: Arc<dyn ResourceProvider>,
        document_uris: Vec<String>,
        start_index: usize,
        nav_state: Option<&str>,
        initial_target: Option<&str>,
        config: RendererInitialConfig,
        prepare: impl FnOnce(&str, load::DocumentLoadSettings) -> Result<html::PreparedDocument, DocumentError>,
    ) -> Result<Self, DocumentError> {
        if document_uris.is_empty() {
            return Err(html::Error::message("publication contains no HTML documents"));
        }
        let saved_nav_state = nav_state.map(str::to_owned);
        let cfi = crate::cfi::PublicationCfi::new(config.publication_cfi_bases.clone());
        let (saved_doc_index, saved_glyph_index) = saved_nav_state
            .as_deref()
            .and_then(|state| {
                if state.starts_with("epubcfi(") {
                    cfi.document_index(state).map(|index| (index, 0))
                } else {
                    RendererCore::parse_nav_state(state)
                }
            })
            .unwrap_or((start_index, 0));
        let saved_doc_index = saved_doc_index.min(document_uris.len().saturating_sub(1));
        let initial_location = initial_target.and_then(|href| {
            Self::resolve_initial_target(provider.as_ref(), &document_uris, saved_doc_index, href)
        });
        let (doc_index, glyph_index, nav_state, initial_anchor) = match initial_location {
            Some((doc_index, anchor)) => (doc_index, 0, None, anchor),
            None => (saved_doc_index, saved_glyph_index, saved_nav_state, None),
        };
        let font_size = config.font_size.clamp(8.0, 64.0).round();
        let column_width = config.column_width.max(1.0);
        let loaded = prepare(
            &document_uris[doc_index],
            load::DocumentLoadSettings {
                root_font_size: font_size,
                column_width,
                reader_overrides: config.style_overrides.clone(),
                image_sizing_policy: config.image_sizing_policy,
                text_composition_policy: config.text_composition_policy,
                note_display: config.note_display,
            },
        )?;
        Ok(Self {
            loaded,
            provider,
            image_loader: None,
            document_uris,
            doc_index,
            glyph_index,
            nav_state,
            initial_anchor,
            config,
            font_revision: None,
            refresh_fonts: false,
        })
    }

    fn resolve_initial_target(
        provider: &dyn ResourceProvider,
        document_uris: &[String],
        base_index: usize,
        href: &str,
    ) -> Option<(usize, Option<String>)> {
        let resolved = html::targets::resolve_link(provider, document_uris.get(base_index)?, href);
        if href.is_empty() || href.starts_with('#') {
            return Some((base_index, resolved.fragment));
        }
        let mut matches = document_uris
            .iter()
            .enumerate()
            .filter(|(_, uri)| *uri == &resolved.resource)
            .map(|(index, _)| index);
        let doc_index = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        Some((doc_index, resolved.fragment))
    }
}

impl RendererCore {
    pub(crate) fn nav_view(&self) -> NavView<'_> {
        NavView {
            doc: self.page.render_view(),
            viewport: &self.viewport,
            frame: &self.page.frame,
        }
    }

    pub(super) fn nav_cx(&mut self) -> (&mut NavigationState, NavContext<'_>) {
        // Disjoint field borrows: navigation state is mutated through the
        // first, everything it reads or writes through the second.
        (
            &mut self.nav,
            NavContext {
                doc: self.page.render_view(),
                viewport: &mut self.viewport,
                frame: &self.page.frame,
                effects: &mut self.effects,
            },
        )
    }

    pub fn restore_glyph_position(&mut self, glyph_idx: u32) {
        let (nav, mut cx) = self.nav_cx();
        nav.restore_glyph_position(&mut cx, glyph_idx);
    }

    pub fn restore_position_from_cfi(&mut self, cfi: &str) -> bool {
        let (nav, mut cx) = self.nav_cx();
        nav.restore_position_from_cfi(&mut cx, cfi)
    }

    pub(crate) fn navigate_cfi(
        &mut self,
        shaper: &mut impl GlyphShaper,
        cfi: &str,
        record_jump: bool,
    ) -> bool {
        let Some(doc) = self
            .nav
            .cfi
            .document_index(cfi)
            .filter(|doc| *doc < self.nav.document_uris().len())
        else {
            return false;
        };
        if self.defer_document_read(doc, NavigationRequest::Cfi(cfi.to_owned(), record_jump)) {
            return true;
        }
        let from = self.nav.current_cfi(self.nav_view());
        if doc != self.nav.current_document() {
            self.load_document_at(shaper, doc, DocAnchor::Start);
            if self.nav.current_document() != doc {
                return false;
            }
        }
        let restored = self.set_cfi_position(cfi);
        if restored
            && record_jump
            && let Some(from) = from
        {
            self.nav.begin_jump(from);
        }
        restored
    }

    pub fn next_line(&mut self, glyph_shaper: &mut impl GlyphShaper) {
        let (nav, mut cx) = self.nav_cx();
        if nav.next_line(&mut cx) {
            self.cancel_pending_navigation();
            return;
        }
        self.continue_past_page(glyph_shaper);
    }

    pub fn prev_line(&mut self, glyph_shaper: &mut impl GlyphShaper) {
        let moved_within_document = {
            let (nav, mut cx) = self.nav_cx();
            nav.prev_line(&mut cx)
        };
        if moved_within_document {
            self.cancel_pending_navigation();
            return;
        }
        if self.nav.current_document() > 0 {
            self.load_document_at(
                glyph_shaper,
                self.nav.current_document() - 1,
                DocAnchor::End,
            );
        } else {
            self.cancel_pending_navigation();
        }
    }

    pub(crate) fn set_progress_fraction(
        &mut self,
        glyph_shaper: &mut impl GlyphShaper,
        fraction: f32,
    ) {
        let (doc, in_doc_fraction) = self.nav.document_at_fraction(fraction);
        if self.defer_document_read(doc, NavigationRequest::Progress(fraction)) {
            return;
        }
        self.set_position(glyph_shaper, doc, None);
        if self.nav.current_document() != doc {
            return;
        }
        if let Some(ResolvedDestination::Line {
            glyph: Some(glyph), ..
        }) = self
            .doc()
            .addressing()
            .destination(DocumentTarget::Fraction(in_doc_fraction))
        {
            self.restore_glyph_position(glyph);
        }
        self.effects.request_repaint();
    }

    pub fn from_provider_with_nav(
        services: RendererServices,
        glyph_shaper: &mut impl GlyphShaper,
        provider: Arc<dyn ResourceProvider>,
        document_uris: Vec<String>,
        start_index: usize,
        nav_state: Option<&str>,
        config: RendererInitialConfig,
    ) -> Result<Self, DocumentError> {
        let prepared = RendererPreparation::from_provider_with_nav(
            provider,
            document_uris,
            start_index,
            nav_state,
            config,
        )?;
        Self::from_preparation(services, glyph_shaper, prepared)
    }

    pub fn from_preparation(
        services: RendererServices,
        glyph_shaper: &mut impl GlyphShaper,
        prepared: RendererPreparation,
    ) -> Result<Self, DocumentError> {
        let update = prepared.document_update();
        let RendererPreparation {
            loaded,
            provider,
            image_loader,
            document_uris,
            doc_index,
            glyph_index,
            nav_state,
            initial_anchor,
            config,
            font_revision: _,
            refresh_fonts: _,
        } = prepared;
        let loaded = loaded
            .finish(update, glyph_shaper)
            ?;
        let mut renderer = Self::new_with_image_loader(
            services,
            loaded,
            provider,
            document_uris,
            doc_index,
            config,
            image_loader,
        );

        renderer.effects.font_loads.push(crate::FontLoadRequest {
            faces: renderer.page.session.font_faces(),
            use_publication_fonts: renderer
                .page
                .configuration()
                .reader_overrides()
                .uses_publication_fonts(),
            provider: renderer.provider.clone(),
        });

        renderer.restore_initial_position(
            glyph_shaper,
            initial_anchor.as_deref(),
            nav_state.as_deref(),
            glyph_index,
        );
        Ok(renderer)
    }

    fn restore_initial_position(
        &mut self,
        glyph_shaper: &mut impl GlyphShaper,
        initial_anchor: Option<&str>,
        nav_state: Option<&str>,
        glyph_index: u32,
    ) {
        if let Some(anchor) = initial_anchor {
            self.navigate_to_href(glyph_shaper, &format!("#{anchor}"));
            return;
        }

        if nav_state.is_some_and(|state| {
            state.trim().starts_with("epubcfi(") && self.restore_position_from_cfi(state.trim())
        }) {
            return;
        }
        if glyph_index > 0 {
            self.restore_glyph_position(glyph_index);
        }
        if nav_state.is_some() && self.nav.anchor_glyph_here().is_none() {
            let glyph = self.nav.current_glyph_position(self.nav_view());
            self.nav.anchor_at(glyph);
        }
    }

    /// Builds a spine item out of a freshly loaded document, at the column
    /// layout the reader is using.
    pub fn parse_nav_state(raw: &str) -> Option<(usize, u32)> {
        use crate::cfi;

        let trimmed = raw.trim();

        if trimmed.starts_with("epubcfi(") {
            let doc_idx = cfi::parse_cfi_spine_only(trimmed)?;
            return Some((doc_idx, 0));
        }

        if let Some((doc_part, glyph_part)) = trimmed.split_once(':') {
            let doc_idx = doc_part.parse::<usize>().ok()?;
            let glyph_idx = glyph_part.parse::<u32>().ok()?;
            return Some((doc_idx, glyph_idx));
        }

        trimmed.parse::<u32>().ok().map(|glyph| (0, glyph))
    }

    pub fn next_page(&mut self, glyph_shaper: &mut impl GlyphShaper) {
        let page = self.page.frame.page();
        let anchor = self.paginator().next_page_anchor(
            page.start_line().map(|_| page.content()),
            self.viewport.start_offset_y(),
        );
        let Some(anchor) = anchor else {
            self.continue_past_page(glyph_shaper);
            return;
        };
        // Local navigation supersedes an earlier chapter read. Boundary
        // turns still go through load_document_at, which reuses pending reads.
        self.cancel_pending_navigation();
        self.viewport.begin_forward_at_anchor(anchor);
        self.effects.request_repaint();
        self.nav.mark_anchor_dirty();
    }

    /// Moves on when the page has nothing further to show.
    ///
    fn continue_past_page(&mut self, glyph_shaper: &mut impl GlyphShaper) {
        let next = self.nav.current_document() + 1;
        if next < self.nav.document_uris().len() {
            self.load_document_at(glyph_shaper, next, DocAnchor::Start);
        } else {
            self.cancel_pending_navigation();
        }
    }

    pub fn prev_page(&mut self, glyph_shaper: &mut impl GlyphShaper) {
        let start_offset_y = self.viewport.start_offset_y();
        let page = self.page.frame.page();
        let anchor = self
            .paginator()
            .previous_page_anchor(page.start_line().map(|_| page.content()), start_offset_y);
        let Some(anchor) = anchor else {
            if self.nav.current_document() > 0 {
                self.load_document_at(
                    glyph_shaper,
                    self.nav.current_document() - 1,
                    DocAnchor::End,
                );
                return;
            }
            self.cancel_pending_navigation();
            let (nav, mut cx) = self.nav_cx();
            nav.restore_forward_offset(&mut cx, 0.0);
            return;
        };

        self.cancel_pending_navigation();
        self.viewport
            .begin_backward_at(anchor.offset_y, anchor.cursor);
        self.effects.request_repaint();
        self.nav.mark_anchor_dirty();
    }

    pub fn next_document(&mut self, glyph_shaper: &mut impl GlyphShaper) {
        if self.nav.current_document() + 1 < self.nav.document_uris().len() {
            self.load_document_at(
                glyph_shaper,
                self.nav.current_document() + 1,
                DocAnchor::Start,
            );
        }
    }

    pub fn prev_document(&mut self, glyph_shaper: &mut impl GlyphShaper) {
        if self.nav.current_document() > 0 {
            self.load_document_at(
                glyph_shaper,
                self.nav.current_document() - 1,
                DocAnchor::End,
            );
        }
    }

    pub fn relayout_for_column_width(
        &mut self,
        glyph_shaper: &mut impl GlyphShaper,
        column_width: f64,
    ) -> Result<(), DocumentError> {
        let next = self.document_update_for_layout(column_width);
        self.apply_document_update(next, glyph_shaper)
    }

    pub fn set_root_font_size(&mut self, glyph_shaper: &mut impl GlyphShaper, new_size: f32) {
        let clamped = new_size.clamp(8.0, 64.0);
        let rounded = clamped.round();
        if (rounded - self.page.root_font_size()).abs() < f32::EPSILON {
            return;
        }
        let next = self.document_update_for_typography(rounded);
        match self.apply_document_update(next, glyph_shaper) {
            Ok(()) => self
                .effects
                .emit(RendererEvent::FontSizeChanged(self.page.root_font_size())),
            Err(error) => self
                .emit_operation_failed(crate::RendererOperation::UpdateDocument, error),
        }
    }

    pub fn set_col_width(&mut self, glyph_shaper: &mut impl GlyphShaper, new_width: f64) {
        if !new_width.is_finite() || new_width <= 0.0 {
            return;
        }
        let width = new_width.max(1.0);
        let base_changed = (width - self.page.layout.base_col_width).abs() >= f64::EPSILON;
        let effective = if self.page.layout.size.width > 0.0 {
            width.min(self.page.layout.size.width)
        } else {
            width
        };
        let effective_changed = (effective - self.page.layout.col_width).abs() >= 0.1;
        if !base_changed && !effective_changed {
            return;
        }
        if effective_changed
            && let Err(error) = self.relayout_for_column_width(glyph_shaper, effective)
        {
            self.emit_operation_failed(crate::RendererOperation::UpdateDocument, error);
            return;
        }
        let base_width = base_changed.then_some(width);
        let effective_width = effective_changed.then_some(effective);
        self.page
            .layout
            .commit_column_width(base_width, effective_width);
        if base_changed {
            self.effects.emit(RendererEvent::ColumnWidthChanged(
                self.page.layout.base_col_width,
            ));
        }
    }

    pub fn set_column_viewport_plan(
        &mut self,
        glyph_shaper: &mut impl GlyphShaper,
        available_width: f64,
        column_width: f64,
        column_count: u8,
        column_gap: f64,
    ) {
        if !available_width.is_finite() || available_width <= 0.0
            || !column_width.is_finite() || column_width <= 0.0
            || !column_gap.is_finite()
        {
            return;
        }
        // The host already fitted this width to its viewport and column count.
        // Preserve fractional widths so rounding cannot discard a whole column.
        let width = column_width.max(1.0);
        let layout = &self.page.layout;
        let request = ColumnViewportRequest {
            available_width: available_width / layout.scale.max(0.1),
            column_width: width,
            column_count: column_count.max(1),
            column_gap: column_gap.max(0.0),
        };
        // Viewport preparation derives the actual count and gap. Compare the
        // host's request separately so an unchanged render cannot repaint
        // itself forever. Still reapply it if another command changed layout.
        if self.column_viewport_request == Some(request)
            && layout.base_col_width == width
            && layout.col_width == width
            && layout.max_col_count == Some(request.column_count)
        {
            return;
        }
        if (width - self.page.layout.col_width).abs() >= 0.1
            && let Err(error) = self.relayout_for_column_width(glyph_shaper, width)
        {
            self.emit_operation_failed(crate::RendererOperation::UpdateDocument, error);
            return;
        }
        self.page.layout.size.width = request.available_width;
        self.page.layout.base_col_width = width;
        self.page.layout.col_width = width;
        self.page.layout.min_col_gap = request.column_gap;
        self.page.layout.max_col_count = Some(request.column_count);
        self.page.layout.recompute_columns();
        self.column_viewport_request = Some(request);
        self.effects.request_repaint();
    }

    /// Reflows the document when its host gives it a different amount of
    /// horizontal space, without changing the reader's preferred column
    /// width.
    pub fn set_available_width(
        &mut self,
        glyph_shaper: &mut impl GlyphShaper,
        available_width: f64,
    ) -> bool {
        if !available_width.is_finite() || available_width <= 0.0 {
            return false;
        }
        let layout_width = available_width / self.page.layout.scale.max(0.1);
        let effective = self.page.layout.base_col_width.min(layout_width);
        if (effective - self.page.layout.col_width).abs() < 0.1 {
            self.page.layout.size.width = layout_width;
            return false;
        }
        if let Err(error) = self.relayout_for_column_width(glyph_shaper, effective) {
            self.emit_operation_failed(crate::RendererOperation::UpdateDocument, error);
            return false;
        }
        self.page.layout.size.width = layout_width;
        self.page.layout.commit_column_width(None, Some(effective));
        true
    }

    pub fn set_scale(&mut self, new_scale: f64) {
        let Some(scale) = self.page.layout.update_scale(new_scale) else {
            return;
        };
        self.effects.emit(RendererEvent::ScaleChanged(scale));
        self.effects.request_repaint();
    }

    pub fn reset_view_state(&mut self) {
        self.note = None;
        self.viewport = ViewportState::default();
        self.page.reset_view_state();
    }
}

#[cfg(test)]
#[path = "nav/tests.rs"]
mod tests;
