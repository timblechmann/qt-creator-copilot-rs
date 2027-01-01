// Copyright (C) 2023 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#pragma once

#include "copilotcontext.h"
#include "copilotrequests.h"

#include <texteditor/texteditor.h>
#include <texteditor/textsuggestion.h>

#include <utils/filepath.h>
#include <utils/result.h>

#include <QtCore/qchronotimer.h>
#include <QtCore/qdeadlinetimer.h>
#include <QtCore/qhash.h>
#include <QtCore/qobject.h>
#include <QtCore/qpointer.h>
#include <QtCore/qset.h>

namespace Utils {
class Process;
}

namespace CopilotRs::Internal {

class NextEdits;

// A suggestion which has been accepted or typed completely stays in the editor
// although there is nothing left of it to show.
void discardConsumedSuggestion(TextEditor::TextEditorWidget *editor);

class CopilotClient final : public QObject
{
    Q_OBJECT

public:
    explicit CopilotClient(const Utils::FilePath &agentPath, QObject *parent = nullptr);
    ~CopilotClient() override;

    bool reachable() const;
    void start();
    void shutdown();
    void applyConfiguration();

    void openDocument(TextEditor::TextDocument *document);
    void closeDocument(TextEditor::TextDocument *document);

    enum class RequestKind { Automatic, Explicit, NextAlternative, PreviousAlternative };
    enum Direction { Previous, Next };

    void scheduleRequest(TextEditor::TextEditorWidget *editor);
    void requestCompletions(TextEditor::TextEditorWidget *editor, RequestKind kind);
    // Fetches alternatives first if there is only one suggestion.
    void cycleSuggestion(TextEditor::TextEditorWidget *editor, Direction direction);
    void cancelRunningRequest(TextEditor::TextEditorWidget *editor);
    // The change following the user's edits, shown if there is no completion.
    void requestNextEdit(TextEditor::TextEditorWidget *editor);

    using StatusHandler = std::function<void(const Utils::Result<Status> &)>;
    void requestCheckStatus(bool localChecksOnly, const StatusHandler &callback);
    void requestSignOut(const StatusHandler &callback);
    void requestSignInInitiate(
        const std::function<void(const Utils::Result<SignInInitiateResult> &)> &callback);
    void requestSignInConfirm(const QString &userCode, const StatusHandler &callback);
    // Model identifiers and their names.
    using ModelsHandler = std::function<void(const QList<std::pair<QString, QString>> &)>;
    void requestListModels(const ModelsHandler &callback);

signals:
    void initialized();
    void finished();

private:
    friend class NextEdits;

    using RawCallback = std::function<void(const Utils::Result<QJsonObject> &, int errorCode)>;
    struct RunningRequest
    {
        int id = 0;
        RequestKind kind = RequestKind::Automatic;
        TextPos position;
        int revision = 0;
        // Expired unless the reply is to be held back.
        QDeadlineTimer showAt{};
        // The suggestion on screen which the reply is meant to replace.
        const TextEditor::TextSuggestion *shown = nullptr;
    };

    int sendRequest(const QString &method, const QJsonObject &params, RawCallback callback = {});
    void sendCancel(int requestId);
    void handleStdout();
    void handleStdoutLine(const QByteArray &line);
    void handleProcessDone();
    void failPendingRequests(const QString &error);
    void closeDisabledDocuments();
    void documentContentsChanged(TextEditor::TextDocument *document, int position, int charsAdded);
    void watchEditor(TextEditor::TextEditorWidget *editor);
    void finishRequest(const Completions &result,
                       int requestId,
                       TextEditor::TextEditorWidget *editor);
    void handlePartialCompletions(int requestId, const QJsonObject &result);
    void handleCompletions(const Completions &result,
                           const RunningRequest &request,
                           TextEditor::TextEditorWidget *editor);
    bool isStillAt(TextEditor::TextEditorWidget *editor, const RunningRequest &request) const;
    void showSuggestions(TextEditor::TextEditorWidget *editor,
                         const QList<TextEditor::TextSuggestion::Data> &suggestions,
                         int current);
    bool isCompletionPending(TextEditor::TextEditorWidget *editor) const;
    void addCounterpart(QJsonObject &params, const Utils::FilePath &filePath);

    Utils::FilePath m_agentPath;
    Utils::Process *m_process = nullptr;
    QByteArray m_stdoutBuffer;
    bool m_reachable = false;
    bool m_shuttingDown = false;
    int m_nextRequestId = 1;
    QHash<int, RawCallback> m_pendingRequests;
    QHash<TextEditor::TextEditorWidget *, RunningRequest> m_runningRequests;
    QHash<Utils::FilePath, int> m_documentVersions;
    // The documents the agent knows about, by the path it knows them by.
    QHash<TextEditor::TextDocument *, Utils::FilePath> m_openedDocuments;
    // Identifiers of the suggestions on screen, by their text.
    QHash<TextEditor::TextEditorWidget *, QHash<QString, QString>> m_suggestionIds;
    QSet<TextEditor::TextEditorWidget *> m_watchedEditors;
    CounterpartFinder m_counterparts;
    QHash<TextEditor::TextEditorWidget *, QChronoTimer *> m_scheduledRequests;
    QHash<TextEditor::TextEditorWidget *, int> m_scheduledPositions;
    QHash<TextEditor::TextEditorWidget *, QDeadlineTimer> m_displayDeadlines;
    NextEdits *m_nextEdits = nullptr;
};

// The plugin owns the single shared client; the auth widget uses it via these.
CopilotClient *sharedCopilotClient();
void setSharedCopilotClient(CopilotClient *client);

} // namespace CopilotRs::Internal
