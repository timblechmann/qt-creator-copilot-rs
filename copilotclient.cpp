// Copyright (C) 2023 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#include "copilotclient.h"

#include "copilotsettings.h"

#include <coreplugin/editormanager/documentmodel.h>
#include <coreplugin/editormanager/editormanager.h>
#include <coreplugin/icore.h>

#include <projectexplorer/projectmanager.h>

#include <texteditor/textdocument.h>
#include <texteditor/texteditor.h>
#include <texteditor/textsuggestion.h>

#include <utils/algorithm.h>
#include <utils/commandline.h>
#include <utils/filepath.h>
#include <utils/qtcassert.h>
#include <utils/qtcprocess.h>

#include <QGuiApplication>
#include <QJsonDocument>
#include <QLoggingCategory>
#include <QPointer>
#include <QTimer>

using namespace TextEditor;
using namespace Utils;
using namespace ProjectExplorer;
using namespace Core;

static Q_LOGGING_CATEGORY(copilotClientLog, "qtc.copilotrs.client", QtWarningMsg)

namespace CopilotRs::Internal {

static QPointer<CopilotClient> &sharedClientStorage()
{
    static QPointer<CopilotClient> client;
    return client;
}

CopilotClient *sharedCopilotClient()
{
    return sharedClientStorage();
}

void setSharedCopilotClient(CopilotClient *client)
{
    sharedClientStorage() = client;
}

static QString uriForFile(const FilePath &filePath)
{
    return filePath.toUrl().toString();
}

static QString languageIdFor(TextDocument *document)
{
    const QString suffix = document->filePath().suffix();
    return suffix.isEmpty() ? document->mimeType() : suffix;
}

static TextPos positionOfCursor(const QTextCursor &cursor)
{
    return {cursor.blockNumber(), cursor.positionInBlock()};
}

static int positionInDocument(const TextPos &pos, QTextDocument *document)
{
    const QTextBlock block = document->findBlockByNumber(pos.line);
    return block.isValid() ? block.position() + pos.character : -1;
}

CopilotClient::CopilotClient(const FilePath &agentPath, QObject *parent)
    : QObject(parent)
    , m_agentPath(agentPath)
{
    auto openDoc = [this](IDocument *document) {
        if (auto *textDocument = qobject_cast<TextDocument *>(document))
            openDocument(textDocument);
    };

    connect(EditorManager::instance(), &EditorManager::documentOpened, this, openDoc);
    connect(EditorManager::instance(),
            &EditorManager::documentClosed,
            this,
            [this](IDocument *document) {
                if (auto *textDocument = qobject_cast<TextDocument *>(document))
                    closeDocument(textDocument);
            });

    for (IDocument *doc : DocumentModel::openedDocuments())
        openDoc(doc);
}

CopilotClient::~CopilotClient()
{
    if (sharedCopilotClient() == this)
        setSharedCopilotClient(nullptr);
}

bool CopilotClient::reachable() const
{
    return m_reachable && m_process && m_process->state() != ProcessState::NotRunning;
}

void CopilotClient::start()
{
    if (m_process)
        return;
    m_process = new Utils::Process(this);
    m_process->setProcessMode(Utils::ProcessMode::Writer);
    m_process->setCommand(CommandLine{m_agentPath});
    connect(m_process, &Utils::Process::readyReadStandardOutput, this, [this] {
        handleStdout();
    });
    connect(m_process, &Utils::Process::readyReadStandardError, this, [this] {
        const QByteArray data = m_process->readAllRawStandardError();
        if (!data.trimmed().isEmpty())
            qCWarning(copilotClientLog) << QString::fromUtf8(data.trimmed());
    });
    connect(m_process, &Utils::Process::done, this, [this] { handleProcessDone(); });
    connect(m_process, &Utils::Process::started, this, [this] {
        m_reachable = true;
        applyConfiguration();
        // Documents opened before the process was running had their
        // documentOpen request dropped by sendRequest(); resync them now
        // that the agent can receive requests.
        for (IDocument *doc : DocumentModel::openedDocuments()) {
            if (auto *textDocument = qobject_cast<TextDocument *>(doc))
                openDocument(textDocument);
        }
        emit initialized();
    });
    m_process->start();
}

void CopilotClient::shutdown()
{
    if (m_shuttingDown)
        return;
    m_shuttingDown = true;
    m_reachable = false;

    auto pending = m_pendingRequests;
    m_pendingRequests.clear();
    m_runningRequests.clear();
    for (auto &callback : pending) {
        if (callback)
            callback(Utils::ResultError("Copilot agent shut down."));
    }

    if (m_process && m_process->state() != ProcessState::NotRunning) {
        m_process->closeWriteChannel();
        auto *timer = new QTimer(this);
        timer->setSingleShot(true);
        timer->setInterval(3000);
        connect(timer, &QTimer::timeout, this, [this, timer] {
            if (m_process && m_process->state() != ProcessState::NotRunning)
                m_process->kill();
            timer->deleteLater();
        });
        timer->start();
    } else {
        QTimer::singleShot(0, this, [this] { emit finished(); });
    }
}

void CopilotClient::handleProcessDone()
{
    m_reachable = false;
    if (m_shuttingDown) {
        emit finished();
        return;
    }
    auto pending = m_pendingRequests;
    m_pendingRequests.clear();
    m_runningRequests.clear();
    for (auto &callback : pending) {
        if (callback)
            callback(Utils::ResultError("Copilot agent exited unexpectedly."));
    }
    emit finished();
}

void CopilotClient::handleStdout()
{
    if (!m_process)
        return;
    m_stdoutBuffer.append(m_process->readAllRawStandardOutput());
    while (true) {
        const int idx = m_stdoutBuffer.indexOf('\n');
        if (idx == -1)
            break;
        const QByteArray line = m_stdoutBuffer.left(idx).trimmed();
        m_stdoutBuffer.remove(0, idx + 1);
        if (!line.isEmpty())
            handleStdoutLine(line);
    }
}

void CopilotClient::handleStdoutLine(const QByteArray &line)
{
    QJsonParseError parseError;
    const QJsonDocument doc = QJsonDocument::fromJson(line, &parseError);
    if (doc.isNull()) {
        qCWarning(copilotClientLog) << "Failed to parse agent output:"
                                    << parseError.errorString() << QString::fromUtf8(line);
        return;
    }
    const QJsonObject obj = doc.object();

    if (obj.value("method").toString() == "log") {
        const QJsonObject params = obj.value("params").toObject();
        const QString level = params.value("level").toString();
        const QString message = params.value("message").toString();
        if (level == "debug")
            qCDebug(copilotClientLog) << message;
        else if (level == "warn")
            qCWarning(copilotClientLog) << message;
        else if (level == "error")
            qCCritical(copilotClientLog) << message;
        else
            qCInfo(copilotClientLog) << message;
        return;
    }

    const int id = obj.value("id").toInt();
    auto it = m_pendingRequests.find(id);
    if (it == m_pendingRequests.end())
        return;
    RawCallback callback = it.value();
    m_pendingRequests.erase(it);
    if (!callback)
        return;
    if (obj.contains("error")) {
        callback(Utils::ResultError(
            obj.value("error").toObject().value("message").toString()));
    } else {
        callback(obj.value("result").toObject());
    }
}

int CopilotClient::sendRequest(const QString &method, const QJsonObject &params,
                               RawCallback callback)
{
    const int id = m_nextRequestId++;
    if (callback)
        m_pendingRequests.insert(id, std::move(callback));
    if (!m_process || m_process->state() == ProcessState::NotRunning) {
        if (m_pendingRequests.contains(id)) {
            auto cb = m_pendingRequests.take(id);
            if (cb)
                cb(Utils::ResultError("Copilot agent is not running."));
        }
        return id;
    }
    const QJsonObject request{{"id", id}, {"method", method}, {"params", params}};
    const QByteArray data = QJsonDocument(request).toJson(QJsonDocument::Compact) + '\n';
    m_process->writeRaw(data);
    return id;
}

void CopilotClient::sendCancel(int requestId)
{
    sendRequest("cancel", {{"id", requestId}});
}

void CopilotClient::applyConfiguration()
{
    sendRequest("configure",
                {{"githubEnterpriseUrl", settings().githubEnterpriseUrl()},
                 {"proxy", settings().proxy()},
                 {"proxyRejectUnauthorized", settings().proxyRejectUnauthorized()},
                 {"editorName", qApp->applicationName()},
                 {"editorVersion", qApp->applicationVersion()},
                 {"pluginVersion", qApp->applicationVersion()}});
}

void CopilotClient::openDocument(TextDocument *document)
{
    auto *project = ProjectManager::projectForFile(document->filePath());
    if (!isCopilotEnabled(project))
        return;

    const FilePath filePath = document->filePath();
    const int version = ++m_documentVersions[filePath];
    sendRequest("documentOpen",
                {{"uri", uriForFile(filePath)},
                 {"languageId", languageIdFor(document)},
                 {"version", version},
                 {"text", document->plainText()}});

    // Qt::UniqueConnection does not support functor connections, so
    // disconnect any previous handler for this document first. openDocument()
    // may be called again when resyncing documents after process start.
    disconnect(document, &TextDocument::contentsChangedWithPosition, this, nullptr);
    connect(document,
            &TextDocument::contentsChangedWithPosition,
            this,
            [this, document](int position, int charsRemoved, int charsAdded) {
                Q_UNUSED(charsRemoved)
                const FilePath path = document->filePath();
                const int newVersion = ++m_documentVersions[path];
                sendRequest("documentChange",
                            {{"uri", uriForFile(path)},
                             {"version", newVersion},
                             {"text", document->plainText()}});

                if (!settings().autoComplete())
                    return;

                auto *project = ProjectManager::projectForFile(path);
                if (!isCopilotEnabled(project))
                    return;

                auto *textEditor = BaseTextEditor::currentTextEditor();
                if (!textEditor || textEditor->document() != document)
                    return;
                TextEditorWidget *widget = textEditor->editorWidget();
                if (widget->isReadOnly() || widget->multiTextCursor().hasMultipleCursors())
                    return;
                const int cursorPosition = widget->textCursor().position();
                if (cursorPosition < position || cursorPosition > position + charsAdded)
                    return;
                scheduleRequest(widget);
            });
}

void CopilotClient::closeDocument(TextDocument *document)
{
    const FilePath filePath = document->filePath();
    m_documentVersions.remove(filePath);
    sendRequest("documentClose", {{"uri", uriForFile(filePath)}});
}

void CopilotClient::scheduleRequest(TextEditorWidget *editor)
{
    cancelRunningRequest(editor);

    auto it = m_scheduledRequests.find(editor);
    if (it == m_scheduledRequests.end()) {
        auto *timer = new QTimer(this);
        timer->setSingleShot(true);
        connect(timer, &QTimer::timeout, this, [this, editor]() {
            auto schedIt = m_scheduledRequests.find(editor);
            if (schedIt != m_scheduledRequests.end()
                && schedIt->cursorPosition == editor->textCursor().position())
                requestCompletions(editor);
        });
        connect(editor, &TextEditorWidget::destroyed, this, [this, editor]() {
            auto schedIt = m_scheduledRequests.find(editor);
            if (schedIt != m_scheduledRequests.end()) {
                delete schedIt->timer;
                m_scheduledRequests.erase(schedIt);
            }
            cancelRunningRequest(editor);
        });
        connect(editor, &TextEditorWidget::cursorPositionChanged, this, [this, editor] {
            cancelRunningRequest(editor);
        });
        it = m_scheduledRequests.insert(editor, {editor->textCursor().position(), timer});
    } else {
        it->cursorPosition = editor->textCursor().position();
    }
    it->timer->start(500);
}

void CopilotClient::requestCompletions(TextEditorWidget *editor)
{
    auto *project = ProjectManager::projectForFile(editor->textDocument()->filePath());

    if (!isCopilotEnabled(project))
        return;

    MultiTextCursor cursor = editor->multiTextCursor();
    if (cursor.hasMultipleCursors() || cursor.hasSelection() || editor->suggestionVisible())
        return;

    const FilePath filePath = editor->textDocument()->filePath();
    const TextPos position = positionOfCursor(cursor.mainCursor());
    const int version = m_documentVersions.value(filePath, 0);
    qCDebug(copilotClientLog) << "Requesting completions for" << uriForFile(filePath)
                              << "at line" << position.line << "character" << position.character;
    // Include the full text so the agent can answer even if it missed the
    // documentOpen/documentChange sync for this URI.
    QJsonObject params{{"uri", uriForFile(filePath)},
                       {"version", version},
                       {"position", toJson(position)},
                       {"languageId", languageIdFor(editor->textDocument())},
                       {"tabSize", 4},
                       {"insertSpaces", true},
                       {"text", editor->textDocument()->plainText()}};
    const int requestId = sendRequest(
        "getCompletions",
        params,
        [this, editor = QPointer<TextEditorWidget>(editor), position](
            const Utils::Result<QJsonObject> &result) {
            QTC_ASSERT(editor, return);
            if (!result) {
                m_runningRequests.remove(editor);
                qCWarning(copilotClientLog) << result.error();
                return;
            }
            handleCompletions(completionsFromJson(*result), position, editor);
        });
    m_runningRequests[editor] = requestId;
}

void CopilotClient::handleCompletions(const Utils::Result<Completions> &result,
                                      const TextPos &requestPosition,
                                      TextEditorWidget *editor)
{
    m_runningRequests.remove(editor);
    if (!result) {
        qCCritical(copilotClientLog) << result.error();
        return;
    }
    qCDebug(copilotClientLog) << "Received" << result->completions.size() << "completions";

    const MultiTextCursor cursors = editor->multiTextCursor();
    if (cursors.hasMultipleCursors()) {
        qCDebug(copilotClientLog) << "Dropping completions: multiple cursors";
        return;
    }

    if (cursors.hasSelection()
        || cursors.mainCursor().position()
               != positionInDocument(requestPosition, editor->document())) {
        qCDebug(copilotClientLog)
            << "Dropping completions: cursor moved or selection, expected position"
            << positionInDocument(requestPosition, editor->document()) << "at line"
            << requestPosition.line << "character" << requestPosition.character << "but cursor is at"
            << cursors.mainCursor().position() << "hasSelection=" << cursors.hasSelection();
        return;
    }

    auto isValidCompletion = [](const Completion &completion) {
        return !completion.text.trimmed().isEmpty();
    };
    QList<Completion> completions = Utils::filtered(result->completions, isValidCompletion);

    for (Completion &completion : completions) {
        if (completion.range.start.line != completion.range.end.line)
            continue; // do not remove trailing whitespaces for multi-line replacements

        const QString completionText = completion.text;
        const int end = int(completionText.size()) - 1; // empty strings have been removed above
        int delta = 0;
        while (delta <= end && completionText[end - delta].isSpace())
            ++delta;

        if (delta > 0)
            completion.text = completionText.chopped(delta);
    }
    qCDebug(copilotClientLog) << "Valid completions:" << completions.size();
    if (completions.isEmpty())
        return;
    auto suggestions = Utils::transform(completions, [editor](const Completion &c) {
        auto toTextPos = [](const TextPos &pos) {
            return Text::Position{pos.line + 1, pos.character};
        };

        // TextSuggestion replaces the whole block with Data.text when applied
        // and draws the replacement document in place of the block, so the
        // text must contain the full line: prefix before the range, the
        // completion, and the suffix after the range. The range starts at
        // the beginning of the line so that filtering while typing compares
        // against the line prefix.
        QString text = c.text;
        Text::Range range{toTextPos(c.range.start), toTextPos(c.range.end)};
        if (c.range.start.line == c.range.end.line) {
            const QTextBlock block = editor->document()->findBlockByNumber(c.range.start.line);
            if (block.isValid()) {
                const QString blockText = block.text();
                text = blockText.left(c.range.start.character) + c.text
                       + blockText.mid(c.range.end.character);
                range.begin = {c.range.start.line + 1, 0};
            }
        }
        return TextSuggestion::Data{range, toTextPos(c.position), text};
    });
    qCDebug(copilotClientLog) << "Inserting suggestion, suggestionVisible before:"
                              << editor->suggestionVisible();
    editor->insertSuggestion(
        std::make_unique<TextEditor::CyclicSuggestion>(suggestions, editor->document()));
    qCDebug(copilotClientLog) << "After insert: suggestionVisible=" << editor->suggestionVisible()
                              << "currentSuggestion=" << (editor->currentSuggestion() != nullptr);
}

void CopilotClient::cancelRunningRequest(TextEditorWidget *editor)
{
    const auto it = m_runningRequests.constFind(editor);
    if (it == m_runningRequests.constEnd())
        return;
    const int requestId = it.value();
    m_runningRequests.erase(it);
    sendCancel(requestId);
}

void CopilotClient::requestCheckStatus(bool localChecksOnly, const StatusHandler &callback)
{
    sendRequest("checkStatus",
                {{"localChecksOnly", localChecksOnly}},
                [callback](const Utils::Result<QJsonObject> &result) {
                    if (!result) {
                        callback(Utils::ResultError(result.error()));
                        return;
                    }
                    callback(statusFromJson(*result));
                });
}

void CopilotClient::requestSignOut(const StatusHandler &callback)
{
    sendRequest("signOut",
                {},
                [callback](const Utils::Result<QJsonObject> &result) {
                    if (!result) {
                        callback(Utils::ResultError(result.error()));
                        return;
                    }
                    callback(statusFromJson(*result));
                });
}

void CopilotClient::requestSignInInitiate(
    const std::function<void(const Utils::Result<SignInInitiateResult> &)> &callback)
{
    sendRequest("signInInitiate",
                {},
                [callback](const Utils::Result<QJsonObject> &result) {
                    if (!result) {
                        callback(Utils::ResultError(result.error()));
                        return;
                    }
                    callback(signInInitiateFromJson(*result));
                });
}

void CopilotClient::requestSignInConfirm(const QString &userCode, const StatusHandler &callback)
{
    sendRequest("signInConfirm",
                {{"userCode", userCode}},
                [callback](const Utils::Result<QJsonObject> &result) {
                    if (!result) {
                        callback(Utils::ResultError(result.error()));
                        return;
                    }
                    callback(statusFromJson(*result));
                });
}

} // namespace CopilotRs::Internal
