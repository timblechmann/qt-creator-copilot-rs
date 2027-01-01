// Copyright (C) 2026 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#include "nextedits.h"

#include "copilotclient.h"
#include "copilotsettings.h"

#include <projectexplorer/projectmanager.h>

#include <texteditor/texteditor.h>

#include <QJsonArray>
#include <QLoggingCategory>
#include <QTextBlock>

using namespace ProjectExplorer;
using namespace TextEditor;
using namespace Utils;

static Q_LOGGING_CATEGORY(nextEditLog, "qtc.copilotrs.nextedit", QtWarningMsg)

namespace CopilotRs::Internal {

// Longer than the delay of completion requests, which go first.
constexpr int nextEditDelayMs = 250;
// How long after an edit, and how close to it, moving the cursor asks for more.
constexpr int recentEditMs = 60000;
constexpr int nearbyLines = 10;
constexpr int maxRecentEdits = 8;

static bool canEdit(TextEditorWidget *editor)
{
    const MultiTextCursor cursor = editor->multiTextCursor();
    return !editor->isReadOnly() && !cursor.hasMultipleCursors() && !cursor.hasSelection();
}

NextEdits::NextEdits(CopilotClient *client)
    : QObject(client)
    , m_client(*client)
{}

void NextEdits::watch(TextEditorWidget *editor)
{
    if (m_editors.contains(editor))
        return;
    Editor &state = m_editors[editor];
    state.timer = new QTimer(this);
    state.timer->setSingleShot(true);
    connect(state.timer, &QTimer::timeout, this, [this, editor] { request(editor); });
    connect(editor, &QObject::destroyed, this, [this, editor] {
        drop(editor);
        delete m_editors.take(editor).timer;
    });
    connect(editor, &TextEditorWidget::cursorPositionChanged, this, [this, editor] {
        const Editor state = m_editors.value(editor);
        if (state.pending && !state.shown) {
            // A selection may have been in the way.
            tryShow(editor);
            return;
        }
        if (state.shown || !settings().autoComplete())
            return;
        if (isNearRecentEdit(editor))
            schedule(editor);
        else
            state.timer->stop();
    });
}

void NextEdits::documentEdited(TextDocument *document, int position, int charsAdded)
{
    if (!settings().nextEditSuggestions())
        return;

    const QList<TextEditorWidget *> editors = m_editors.keys();
    for (TextEditorWidget *editor : editors) {
        if (editor->textDocument() == document)
            drop(editor);
    }

    if (!m_documents.contains(document)) {
        // Reloading is not editing.
        connect(document, &Core::IDocument::reloadFinished, this, [this, document] {
            documentClosed(document);
        });
    }
    Document &state = m_documents[document];
    state.recent = QDeadlineTimer(recentEditMs);
    QTextCursor cursor(document->document());
    cursor.setPosition(qBound(0, position, document->document()->characterCount() - 1));
    state.edits.append(cursor);
    if (state.edits.size() > maxRecentEdits)
        state.edits.removeFirst();

    auto textEditor = BaseTextEditor::currentTextEditor();
    if (!settings().autoComplete() || !textEditor || textEditor->document() != document)
        return;
    TextEditorWidget *editor = textEditor->editorWidget();
    const int cursorPosition = editor->textCursor().position();
    if (cursorPosition < position || cursorPosition > position + charsAdded)
        return;
    watch(editor);
    m_client.m_displayDeadlines.insert(editor,
                                       QDeadlineTimer(settings().displayDelay(),
                                                      Qt::PreciseTimer));
    schedule(editor);
}

void NextEdits::documentClosed(TextDocument *document)
{
    const QList<TextEditorWidget *> editors = m_editors.keys();
    for (TextEditorWidget *editor : editors) {
        if (editor->textDocument() == document) {
            m_editors.value(editor).timer->stop();
            drop(editor);
        }
    }
    m_documents.remove(document);
    disconnect(document, nullptr, this, nullptr);
}

void NextEdits::schedule(TextEditorWidget *editor)
{
    watch(editor);
    m_editors.value(editor).timer->start(nextEditDelayMs);
}

bool NextEdits::isNearRecentEdit(TextEditorWidget *editor) const
{
    const auto it = m_documents.constFind(editor->textDocument());
    if (it == m_documents.constEnd() || it->recent.hasExpired())
        return false;
    const int line = editor->textCursor().blockNumber();
    for (const QTextCursor &edit : it->edits) {
        if (qAbs(edit.blockNumber() - line) <= nearbyLines)
            return true;
    }
    return false;
}

void NextEdits::requestNow(TextEditorWidget *editor)
{
    if (!settings().nextEditSuggestions() || !isNearRecentEdit(editor))
        return;
    watch(editor);
    m_editors[editor].requestedRevision = -1;
    m_client.m_displayDeadlines.remove(editor);
    request(editor);
}

void NextEdits::request(TextEditorWidget *editor)
{
    if (!settings().nextEditSuggestions() || !canEdit(editor) || !isNearRecentEdit(editor))
        return;
    TextDocument *document = editor->textDocument();
    const FilePath filePath = document->filePath();
    if (!isCopilotEnabled(ProjectManager::projectForFile(filePath)))
        return;
    // Open documents may be used as context.
    m_client.closeDisabledDocuments();
    if (m_client.m_openedDocuments.value(document) != filePath)
        return;

    const QTextCursor cursor = editor->textCursor();
    const int revision = editor->document()->revision();
    const int line = cursor.blockNumber();
    Editor &state = m_editors[editor];
    if (state.requestedRevision == revision && state.requestedLine == line)
        return;
    if (state.requestId)
        m_client.sendCancel(state.requestId);
    state.requestedRevision = revision;
    state.requestedLine = line;

    qCDebug(nextEditLog) << "Requesting next edit for" << filePath << "at line" << line;
    const int requestId = m_client.m_nextRequestId;
    state.requestId = requestId;
    m_client.sendRequest(
        "getNextEdit",
        {{"uri", filePath.toUrl().toString()},
         {"version", m_client.m_documentVersions.value(filePath, 0)},
         {"position", toJson(TextPos{line, cursor.positionInBlock()})}},
        [this, editor = QPointer<TextEditorWidget>(editor), requestId, revision](
            const Result<QJsonObject> &result, int) {
            if (!editor || m_editors.value(editor).requestId != requestId)
                return;
            Editor &state = m_editors[editor];
            state.requestId = 0;
            if (!result) {
                qCDebug(nextEditLog) << result.error();
                return;
            }
            const QJsonObject edit = result->value("edit").toObject();
            if (edit.isEmpty() || state.shown)
                return;
            QStringList lines = edit.value("text").toString().split('\n');
            // Every line is terminated.
            lines.removeLast();
            state.pending = Pending{{edit.value("id").toString(),
                                     edit.value("startLine").toInt(),
                                     edit.value("endLine").toInt(),
                                     lines},
                                    revision,
                                    m_client.m_displayDeadlines.value(editor)};
            tryShow(editor);
        });
}

void NextEdits::tryShow(TextEditorWidget *editor)
{
    const auto it = m_editors.find(editor);
    if (it == m_editors.end() || !it->pending || it->shown)
        return;
    const Pending pending = *it->pending;
    const NextEdit &edit = pending.edit;
    if (editor->document()->revision() != pending.revision || edit.startLine < 0
        || edit.startLine > edit.endLine || edit.endLine > editor->document()->blockCount()) {
        it->pending.reset();
        return;
    }
    if (m_client.isCompletionPending(editor))
        return;
    discardConsumedSuggestion(editor);
    if (editor->suggestionVisible()) {
        it->pending.reset();
        return;
    }
    if (!canEdit(editor))
        return;
    if (!pending.showAt.hasExpired()) {
        QTimer::singleShot(pending.showAt.remainingTime(), Qt::PreciseTimer, this,
                           [this, editor = QPointer<TextEditorWidget>(editor)] {
                               if (editor)
                                   tryShow(editor);
                           });
        return;
    }

    auto shown = new NextEditSuggestion(editor, edit, pending.revision, this);
    it->shown = shown;
    connect(shown, &NextEditSuggestion::dismissed, this, [this, editor, id = edit.id] {
        m_client.sendRequest("nextEditDismissed", {{"id", id}});
        drop(editor);
    });
}

void NextEdits::removeShown(Editor &state)
{
    if (!state.shown)
        return;
    // It may be the sender of the signal which leads here.
    state.shown->disconnect(this);
    state.shown->close();
    state.shown->deleteLater();
    state.shown = nullptr;
}

void NextEdits::drop(TextEditorWidget *editor)
{
    const auto it = m_editors.find(editor);
    if (it == m_editors.end())
        return;
    if (it->requestId)
        m_client.sendCancel(it->requestId);
    it->requestId = 0;
    it->pending.reset();
    removeShown(*it);
}

void NextEdits::completionStarted(TextEditorWidget *editor)
{
    const auto it = m_editors.find(editor);
    if (it != m_editors.end())
        removeShown(*it);
}

void NextEdits::completionSettled(TextEditorWidget *editor)
{
    // Whatever ended the completion may be followed by another one.
    QTimer::singleShot(0, this, [this, editor = QPointer<TextEditorWidget>(editor)] {
        if (editor)
            tryShow(editor);
    });
}

void NextEdits::clear()
{
    const QList<TextEditorWidget *> editors = m_editors.keys();
    for (TextEditorWidget *editor : editors) {
        m_editors.value(editor).timer->stop();
        drop(editor);
    }
    m_documents.clear();
}

} // namespace CopilotRs::Internal
