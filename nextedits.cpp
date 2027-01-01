// Copyright (C) 2026 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#include "nextedits.h"

#include "copilotclient.h"
#include "copilotsettings.h"

#include <projectexplorer/projectmanager.h>

#include <texteditor/texteditor.h>

#include <QtGui/qtextobject.h>

#include <QtCore/qjsonarray.h>
#include <QtCore/qloggingcategory.h>
#include <QtCore/qtimer.h>

#include <algorithm>
#include <chrono>
#include <cstdlib>

using namespace ProjectExplorer;
using namespace TextEditor;
using namespace Utils;
using namespace Qt::StringLiterals;
using namespace std::chrono_literals;

namespace CopilotRs::Internal {

static Q_LOGGING_CATEGORY(nextEditLog, "qtc.copilotrs.nextedit", QtWarningMsg);

// Longer than the delay of completion requests, which go first.
constexpr auto nextEditDelay = 250ms;
// How long after an edit, and how close to it, moving the cursor asks for more.
constexpr auto recentEditTime = 60s;
constexpr int nearbyLines = 10;
constexpr int maxRecentEdits = 8;
static const QString waitingForCompletion = u"waiting for a completion"_s;

static bool canEdit(TextEditorWidget *editor)
{
    const MultiTextCursor cursor = editor->multiTextCursor();
    return !editor->isReadOnly() && !cursor.hasMultipleCursors() && !cursor.hasSelection();
}

static void logFate(const NextEdit &edit, const QString &fate)
{
    const QString place = edit.endLine > edit.startLine
                              ? u"of lines %1-%2"_s.arg(edit.startLine + 1).arg(edit.endLine)
                              : u"before line %1"_s.arg(edit.startLine + 1);
    qCDebug(nextEditLog).noquote() << "Next edit" << place << fate;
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
    state.timer = new QChronoTimer(nextEditDelay, this);
    state.timer->setSingleShot(true);
    state.timer->callOnTimeout(this, [this, editor] { request(editor); });
    connect(editor, &QObject::destroyed, this, [this, editor] {
        drop(editor, u"the editor is closed"_s);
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
            drop(editor, u"the document has changed"_s);
    }

    if (!m_documents.contains(document)) {
        // Reloading is not editing.
        connect(document, &Core::IDocument::reloadFinished, this, [this, document] {
            documentClosed(document);
        });
    }
    Document &state = m_documents[document];
    state.recent = QDeadlineTimer(recentEditTime);
    QTextCursor cursor(document->document());
    cursor.setPosition(std::clamp(position, 0, document->document()->characterCount() - 1));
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
    m_client.m_displayDeadlines.insert(
        editor,
        QDeadlineTimer(std::chrono::milliseconds(settings().displayDelay()), Qt::PreciseTimer));
    schedule(editor);
}

void NextEdits::documentClosed(TextDocument *document)
{
    const QList<TextEditorWidget *> editors = m_editors.keys();
    for (TextEditorWidget *editor : editors) {
        if (editor->textDocument() == document) {
            m_editors.value(editor).timer->stop();
            drop(editor, u"the document is closed or reloaded"_s);
        }
    }
    m_documents.remove(document);
    disconnect(document, nullptr, this, nullptr);
}

void NextEdits::schedule(TextEditorWidget *editor)
{
    watch(editor);
    m_editors.value(editor).timer->start();
}

bool NextEdits::isNearRecentEdit(TextEditorWidget *editor) const
{
    const auto it = m_documents.constFind(editor->textDocument());
    if (it == m_documents.constEnd() || it->recent.hasExpired())
        return false;
    const int line = editor->textCursor().blockNumber();
    for (const QTextCursor &edit : it->edits) {
        if (std::abs(edit.blockNumber() - line) <= nearbyLines)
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

    qCDebug(nextEditLog) << "Requesting next edit for" << filePath << "at line" << line + 1;
    const int requestId = m_client.m_nextRequestId;
    state.requestId = requestId;
    m_client.sendRequest(
        u"getNextEdit"_s,
        {{u"uri"_s, filePath.toUrl().toString()},
         {u"version"_s, m_client.m_documentVersions.value(filePath, 0)},
         {u"position"_s, toJson(TextPos{line, cursor.positionInBlock()})}},
        [this,
         editor = QPointer<TextEditorWidget>(editor),
         requestId,
         revision](const Result<QJsonObject> &result, int) {
            const QJsonObject edit = result ? result->value(u"edit"_s).toObject() : QJsonObject();
            const NextEdit received{
                edit.value(u"id"_s).toString(),
                edit.value(u"startLine"_s).toInt(),
                edit.value(u"endLine"_s).toInt(),
                {}};
            if (!editor || m_editors.value(editor).requestId != requestId) {
                if (!edit.isEmpty())
                    logFate(received, u"discarded: no longer wanted"_s);
                return;
            }
            Editor &state = m_editors[editor];
            state.requestId = 0;
            if (!result) {
                qCDebug(nextEditLog) << result.error();
                return;
            }
            if (edit.isEmpty())
                return;
            if (state.shown) {
                logFate(received, u"discarded: another one is shown"_s);
                return;
            }
            QStringList lines = edit.value(u"text"_s).toString().split(u'\n');
            // Every line is terminated.
            lines.removeLast();
            state.pending = Pending{received, revision, m_client.m_displayDeadlines.value(editor)};
            state.pending->edit.lines = lines;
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
    const auto discard = [&it, &edit](const QString &reason) {
        logFate(edit, u"discarded: "_s + reason);
        it->pending.reset();
    };
    const auto holdBack = [&it, &edit](const QString &reason) {
        if (it->pending->heldBack == reason)
            return;
        it->pending->heldBack = reason;
        logFate(edit, u"held back: "_s + reason);
    };
    if (editor->document()->revision() != pending.revision) {
        discard(u"the document has changed"_s);
        return;
    }
    if (edit.startLine < 0 || edit.startLine > edit.endLine
        || edit.endLine > editor->document()->blockCount()) {
        discard(u"it is not within the document"_s);
        return;
    }
    if (m_client.isCompletionPending(editor)) {
        holdBack(waitingForCompletion);
        return;
    }
    discardConsumedSuggestion(editor);
    if (editor->suggestionVisible()) {
        discard(u"ghost text is visible"_s);
        return;
    }
    if (!canEdit(editor)) {
        holdBack(u"the editor is read-only or has a selection or several cursors"_s);
        return;
    }
    if (!pending.showAt.hasExpired()) {
        holdBack(u"the display delay has not passed"_s);
        QTimer::singleShot(
            pending.showAt.remainingTimeAsDuration(),
            Qt::PreciseTimer,
            this,
            [this, editor = QPointer<TextEditorWidget>(editor)] {
                if (editor)
                    tryShow(editor);
            });
        return;
    }

    auto shown = new NextEditSuggestion(editor, edit, pending.revision, this);
    it->shown = shown;
    logFate(edit, u"shown"_s);
    connect(shown, &NextEditSuggestion::dismissed, this, [this, editor, edit] {
        logFate(edit, u"dismissed"_s);
        m_client.sendRequest(u"nextEditDismissed"_s, {{u"id"_s, edit.id}});
        forget(editor);
    });
    connect(shown, &NextEditSuggestion::applied, this, [this, editor, edit] {
        logFate(edit, u"applied"_s);
        forget(editor);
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

// For what has been logged already.
void NextEdits::forget(TextEditorWidget *editor)
{
    const auto it = m_editors.find(editor);
    if (it == m_editors.end())
        return;
    it->pending.reset();
    removeShown(*it);
    drop(editor, {});
}

void NextEdits::drop(TextEditorWidget *editor, const QString &reason)
{
    const auto it = m_editors.find(editor);
    if (it == m_editors.end())
        return;
    if (it->requestId)
        m_client.sendCancel(it->requestId);
    it->requestId = 0;
    if (it->shown)
        logFate(it->shown->edit(), u"removed: "_s + reason);
    else if (it->pending)
        logFate(it->pending->edit, u"discarded: "_s + reason);
    it->pending.reset();
    removeShown(*it);
}

void NextEdits::completionStarted(TextEditorWidget *editor)
{
    const auto it = m_editors.find(editor);
    if (it == m_editors.end() || !it->shown)
        return;
    logFate(it->shown->edit(), u"held back: "_s + waitingForCompletion);
    if (it->pending)
        it->pending->heldBack = waitingForCompletion;
    removeShown(*it);
}

void NextEdits::completionSettled(TextEditorWidget *editor)
{
    // Whatever ended the completion may be followed by another one.
    QTimer::singleShot(0ms, this, [this, editor = QPointer<TextEditorWidget>(editor)] {
        if (editor)
            tryShow(editor);
    });
}

void NextEdits::clear()
{
    const QList<TextEditorWidget *> editors = m_editors.keys();
    for (TextEditorWidget *editor : editors) {
        m_editors.value(editor).timer->stop();
        drop(editor, u"Copilot is restarted or disabled"_s);
    }
    m_documents.clear();
}

} // namespace CopilotRs::Internal
