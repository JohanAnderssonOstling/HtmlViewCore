//! Publication reading sessions bind engine streams to navigation and CFIs.
use super::*;
use html::reading::ReadingStream;
use std::ops::Range;

pub struct ReadingSession {
    document: usize,
    revision: u64,
    /// Document-local indexing and chunk handles are owned by the engine API.
    pub content: ReadingStream,
}

impl ReadingSession {
    pub fn document(&self) -> usize {
        self.document
    }
    fn accepts<S: GlyphShaper>(&self, view: &RendererSession<S>) -> bool {
        view.navigation_revision() == self.revision
            && view.core.nav.current_document() == self.document
    }
}

pub struct FollowedReading {
    pub location: Option<String>,
    pub moved: bool,
}

impl<S: GlyphShaper> RendererSession<S> {
    /// The host selects publication locations; the engine owns block indexing,
    /// lazy extraction, cursor mapping, and chunk highlight handles.
    pub fn reading_session(&self, mut include: impl FnMut(&str) -> bool) -> Option<ReadingSession> {
        let document = self.reading_document()?;
        let cursor = self.core.page.geometry().reading_start();
        let stream = self
            .render_view()
            .addressing()
            .reading_stream(cursor, |item| {
                self.reading_target_cfi(item)
                    .is_none_or(|cfi| include(&cfi))
            });
        Some(ReadingSession {
            document,
            revision: self.navigation_revision(),
            content: stream,
        })
    }

    pub fn reading_location(&self, session: &ReadingSession, index: usize) -> Option<String> {
        session.accepts(self).then_some(())?;
        self.reading_target_cfi(session.content.target(index)?)
    }

    pub fn reading_chunk(
        &self,
        session: &mut ReadingSession,
        index: usize,
        cursor: u32,
        max_chars: usize,
        select: impl FnOnce(&str) -> Option<Range<usize>>,
    ) -> Option<(String, u64, Option<u32>)> {
        session.accepts(self).then_some(())?;
        session.content.read_chunk(
            self.render_view().addressing(),
            index,
            cursor,
            max_chars,
            select,
        )
    }

    pub fn follow_reading_chunk(
        &mut self,
        session: &mut ReadingSession,
        marker: u64,
    ) -> Option<FollowedReading> {
        session.accepts(self).then_some(())?;
        let target = session.content.follow(marker)?;
        let location = self.reading_target_cfi(&target);
        let moved = self.follow_reading_target(target);
        Some(FollowedReading { location, moved })
    }

    pub fn clear_reading(&mut self) {
        self.apply(RendererCommand::SetReadingTarget(None));
    }
}
