// Copyright (C) 2026 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#pragma once

#include "nexteditsuggestion.h"

#include <texteditor/textdocument.h>

#include <QtGui/qtextcursor.h>

#include <QtCore/qchronotimer.h>
#include <QtCore/qdeadlinetimer.h>
#include <QtCore/qhash.h>

#include <optional>

namespace CopilotRs::Internal {

class CopilotClient;

// Requests next edit suggestions and decides when to show them.
class NextEdits final : public QObject
{
    Q_OBJECT

public:
    explicit NextEdits(CopilotClient *client);

    void documentEdited(TextEditor::TextDocument *document, int position, int charsAdded);
    void documentClosed(TextEditor::TextDocument *document);
    // A completion at the cursor goes first.
    void completionStarted(TextEditor::TextEditorWidget *editor);
    void completionSettled(TextEditor::TextEditorWidget *editor);
    // Asked for by the user.
    void requestNow(TextEditor::TextEditorWidget *editor);
    void clear();

private:
    struct Pending
    {
        NextEdit edit;
        int revision = 0;
        QDeadlineTimer showAt;
        // Why it is not shown yet, as far as that has been logged.
        QString heldBack = {};
    };
    struct Editor
    {
        QChronoTimer *timer = nullptr;
        int requestId = 0;
        // Where the latest request was made.
        int requestedRevision = -1;
        int requestedLine = -1;
        std::optional<Pending> pending;
        NextEditSuggestion *shown = nullptr;
    };
    struct Document
    {
        // Lines edited lately.
        QList<QTextCursor> edits;
        QDeadlineTimer recent;
    };

    void watch(TextEditor::TextEditorWidget *editor);
    void schedule(TextEditor::TextEditorWidget *editor);
    bool isNearRecentEdit(TextEditor::TextEditorWidget *editor) const;
    void request(TextEditor::TextEditorWidget *editor);
    void tryShow(TextEditor::TextEditorWidget *editor);
    // Removes the preview and forgets what was requested.
    void drop(TextEditor::TextEditorWidget *editor, const QString &reason);
    void forget(TextEditor::TextEditorWidget *editor);
    void removeShown(Editor &state);

    CopilotClient &m_client;
    QHash<TextEditor::TextEditorWidget *, Editor> m_editors;
    QHash<TextEditor::TextDocument *, Document> m_documents;
};

} // namespace CopilotRs::Internal
