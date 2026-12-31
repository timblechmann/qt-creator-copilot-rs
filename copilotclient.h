// Copyright (C) 2023 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#pragma once

#include "copilotrequests.h"

#include <texteditor/texteditor.h>

#include <utils/filepath.h>
#include <utils/result.h>

#include <QHash>
#include <QObject>
#include <QTimer>

namespace Utils {
class Process;
}

namespace CopilotRs::Internal {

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

    void scheduleRequest(TextEditor::TextEditorWidget *editor);
    void requestCompletions(TextEditor::TextEditorWidget *editor);
    void cancelRunningRequest(TextEditor::TextEditorWidget *editor);

    using StatusHandler = std::function<void(const Utils::Result<Status> &)>;
    void requestCheckStatus(bool localChecksOnly, const StatusHandler &callback);
    void requestSignOut(const StatusHandler &callback);
    void requestSignInInitiate(
        const std::function<void(const Utils::Result<SignInInitiateResult> &)> &callback);
    void requestSignInConfirm(const QString &userCode, const StatusHandler &callback);

signals:
    void initialized();
    void finished();

private:
    using RawCallback = std::function<void(const Utils::Result<QJsonObject> &)>;
    int sendRequest(const QString &method, const QJsonObject &params, RawCallback callback = {});
    void sendCancel(int requestId);
    void handleStdout();
    void handleStdoutLine(const QByteArray &line);
    void handleProcessDone();
    void handleCompletions(const Utils::Result<Completions> &result,
                           const TextPos &requestPosition,
                           TextEditor::TextEditorWidget *editor);

    Utils::FilePath m_agentPath;
    Utils::Process *m_process = nullptr;
    QByteArray m_stdoutBuffer;
    bool m_reachable = false;
    bool m_shuttingDown = false;
    int m_nextRequestId = 1;
    QHash<int, RawCallback> m_pendingRequests;
    QHash<TextEditor::TextEditorWidget *, int> m_runningRequests;
    QHash<Utils::FilePath, int> m_documentVersions;
    struct ScheduleData
    {
        int cursorPosition = -1;
        QTimer *timer = nullptr;
    };
    QHash<TextEditor::TextEditorWidget *, ScheduleData> m_scheduledRequests;
};

// The plugin owns the single shared client; the auth widget uses it via these.
CopilotClient *sharedCopilotClient();
void setSharedCopilotClient(CopilotClient *client);

} // namespace CopilotRs::Internal
