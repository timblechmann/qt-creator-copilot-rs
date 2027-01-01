// Copyright (C) 2023 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#include "copilotclient.h"

#include "copilotsettings.h"
#include "nextedits.h"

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
#include <QJsonArray>
#include <QJsonDocument>
#include <QLoggingCategory>
#include <QPointer>
#include <QTimer>

using namespace TextEditor;
using namespace Utils;
using namespace ProjectExplorer;
using namespace Core;

static Q_LOGGING_CATEGORY(copilotClientLog, "qtc.copilotrs.client", QtWarningMsg)

constexpr int requestDelayMs = 150;
constexpr int cancelledErrorCode = -32800;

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
    m_nextEdits = new NextEdits(this);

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

    m_nextEdits->clear();
    failPendingRequests("Copilot agent shut down.");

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
    m_nextEdits->clear();
    if (m_shuttingDown) {
        emit finished();
        return;
    }
    failPendingRequests("Copilot agent exited unexpectedly.");
    emit finished();
}

void CopilotClient::failPendingRequests(const QString &error)
{
    const auto pending = m_pendingRequests;
    m_pendingRequests.clear();
    m_runningRequests.clear();
    for (const RawCallback &callback : pending) {
        if (callback)
            callback(Utils::ResultError(error), 0);
    }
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

    if (obj.value("method").toString() == "partialCompletions") {
        const QJsonObject params = obj.value("params").toObject();
        handlePartialCompletions(params.value("id").toInt(), params);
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
        const QJsonObject error = obj.value("error").toObject();
        callback(Utils::ResultError(error.value("message").toString()),
                 error.value("code").toInt());
    } else {
        callback(obj.value("result").toObject(), 0);
    }
}

int CopilotClient::sendRequest(const QString &method, const QJsonObject &params,
                               RawCallback callback)
{
    const int id = m_nextRequestId++;
    if (!m_process || m_process->state() == ProcessState::NotRunning) {
        if (callback)
            callback(Utils::ResultError("Copilot agent is not running."), 0);
        return id;
    }
    if (callback)
        m_pendingRequests.insert(id, std::move(callback));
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
                 {"pluginVersion", qApp->applicationVersion()},
                 {"model", settings().model()},
                 {"useOpenFileContext", settings().useOpenFilesContext()}});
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
                 {"relativePath", relativePathFor(filePath)},
                 {"version", version},
                 {"text", document->plainText()}});
    if (m_process && m_process->state() != ProcessState::NotRunning)
        m_openedDocuments.insert(document, filePath);
    m_counterparts.invalidate();

    // Qt::UniqueConnection does not support functor connections, so
    // disconnect any previous handler for this document first. openDocument()
    // may be called again when resyncing documents after process start.
    disconnect(document, &TextDocument::contentsChangedWithPosition, this, nullptr);
    connect(document,
            &TextDocument::contentsChangedWithPosition,
            this,
            [this, document](int position, int, int charsAdded) {
                documentContentsChanged(document, position, charsAdded);
            });
    connect(document, &QObject::destroyed, this, [this, document] {
        m_openedDocuments.remove(document);
    });
}

void CopilotClient::closeDisabledDocuments()
{
    const QList<TextDocument *> documents = m_openedDocuments.keys();
    for (TextDocument *document : documents) {
        if (!isCopilotEnabled(ProjectManager::projectForFile(document->filePath())))
            closeDocument(document);
    }
}

void CopilotClient::documentContentsChanged(TextDocument *document, int position, int charsAdded)
{
    const FilePath path = document->filePath();
    if (!isCopilotEnabled(ProjectManager::projectForFile(path))) {
        if (m_openedDocuments.contains(document))
            closeDocument(document);
        return;
    }

    const FilePath openedPath = m_openedDocuments.value(document);
    if (openedPath != path) {
        // Saved under another name, or Copilot was disabled for it until now.
        if (!openedPath.isEmpty())
            closeDocument(document);
        openDocument(document);
    } else {
        const int newVersion = ++m_documentVersions[path];
        sendRequest("documentChange",
                    {{"uri", uriForFile(path)},
                     {"version", newVersion},
                     {"text", document->plainText()}});
    }

    m_nextEdits->documentEdited(document, position, charsAdded);

    if (!settings().autoComplete())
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
}

void CopilotClient::closeDocument(TextDocument *document)
{
    m_nextEdits->documentClosed(document);
    FilePath filePath = m_openedDocuments.take(document);
    if (filePath.isEmpty())
        filePath = document->filePath();
    m_documentVersions.remove(filePath);
    sendRequest("documentClose", {{"uri", uriForFile(filePath)}});
}

void CopilotClient::watchEditor(TextEditorWidget *editor)
{
    if (m_watchedEditors.contains(editor))
        return;
    m_watchedEditors.insert(editor);
    connect(editor, &TextEditorWidget::destroyed, this, [this, editor] {
        delete m_scheduledRequests.take(editor);
        m_scheduledPositions.remove(editor);
        m_displayDeadlines.remove(editor);
        m_suggestionIds.remove(editor);
        m_watchedEditors.remove(editor);
        cancelRunningRequest(editor);
    });
    connect(editor, &TextEditorWidget::cursorPositionChanged, this, [this, editor] {
        cancelRunningRequest(editor);
    });
    connect(editor, &TextEditorWidget::selectionChanged, this, [this, editor] {
        if (editor->textCursor().hasSelection())
            cancelRunningRequest(editor);
    });
}

void CopilotClient::scheduleRequest(TextEditorWidget *editor)
{
    cancelRunningRequest(editor);
    watchEditor(editor);

    QTimer *&timer = m_scheduledRequests[editor];
    if (!timer) {
        timer = new QTimer(this);
        timer->setSingleShot(true);
        connect(timer, &QTimer::timeout, this, [this, editor] {
            if (m_scheduledPositions.value(editor, -1) == editor->textCursor().position())
                requestCompletions(editor, RequestKind::Automatic);
            // It need not have sent anything.
            m_nextEdits->completionSettled(editor);
        });
    }
    m_scheduledPositions.insert(editor, editor->textCursor().position());
    m_displayDeadlines.insert(editor,
                              QDeadlineTimer(settings().displayDelay(), Qt::PreciseTimer));
    timer->start(requestDelayMs);
}

void CopilotClient::addCounterpart(QJsonObject &params, const FilePath &filePath)
{
    if (!settings().useOpenFilesContext())
        return;
    const FilePath counterpart = m_counterparts.counterpart(filePath);
    if (counterpart.isEmpty()
        || !isCopilotEnabled(ProjectManager::projectForFile(counterpart))) {
        return;
    }
    QJsonObject object{{"uri", uriForFile(counterpart)},
                       {"relativePath", relativePathFor(counterpart)}};
    // The agent has the text of open documents already.
    if (!m_openedDocuments.values().contains(counterpart))
        object.insert("text", m_counterparts.contents(counterpart));
    params.insert("counterpart", object);
}

void discardConsumedSuggestion(TextEditorWidget *editor)
{
    TextSuggestion *suggestion = editor->currentSuggestion();
    if (suggestion
        && suggestion->replacementDocument()->toPlainText() == editor->textCursor().block().text()) {
        editor->clearSuggestion();
    }
}

void CopilotClient::requestNextEdit(TextEditorWidget *editor)
{
    m_nextEdits->requestNow(editor);
}

bool CopilotClient::isCompletionPending(TextEditorWidget *editor) const
{
    const QTimer *scheduled = m_scheduledRequests.value(editor);
    return m_runningRequests.contains(editor) || (scheduled && scheduled->isActive());
}

void CopilotClient::requestCompletions(TextEditorWidget *editor, RequestKind kind)
{
    TextDocument *document = editor->textDocument();
    auto *project = ProjectManager::projectForFile(document->filePath());

    if (!isCopilotEnabled(project))
        return;

    const bool alternatives = kind == RequestKind::NextAlternative
                              || kind == RequestKind::PreviousAlternative;
    discardConsumedSuggestion(editor);
    MultiTextCursor cursor = editor->multiTextCursor();
    if (cursor.hasMultipleCursors() || cursor.hasSelection()
        || (editor->suggestionVisible() && !alternatives)) {
        return;
    }

    // A pending automatic request must not replace an explicit one.
    if (QTimer *scheduled = m_scheduledRequests.value(editor))
        scheduled->stop();
    cancelRunningRequest(editor);
    watchEditor(editor);
    // Open documents may be used as context.
    closeDisabledDocuments();

    const FilePath filePath = document->filePath();
    const TextPos position = positionOfCursor(cursor.mainCursor());
    qCDebug(copilotClientLog) << "Requesting completions for" << uriForFile(filePath)
                              << "at line" << position.line << "character" << position.character;
    QJsonObject params{{"uri", uriForFile(filePath)},
                       {"version", m_documentVersions.value(filePath, 0)},
                       {"position", toJson(position)},
                       {"languageId", languageIdFor(document)},
                       {"relativePath", relativePathFor(filePath)},
                       {"explicit", kind != RequestKind::Automatic},
                       {"diagnostics", diagnosticsNear(document, position.line)},
                       {"tabSize", 4},
                       {"insertSpaces", true}};
    // The agent only needs the text if it does not have the document.
    if (m_openedDocuments.value(document) != filePath)
        params.insert("text", document->plainText());
    addCounterpart(params, filePath);

    const int requestId = m_nextRequestId;
    RunningRequest request{requestId, kind, position, editor->document()->revision()};
    if (alternatives)
        request.shown = editor->currentSuggestion();
    if (kind == RequestKind::Automatic)
        request.showAt = m_displayDeadlines.value(editor);
    m_runningRequests.insert(editor, request);
    m_nextEdits->completionStarted(editor);

    sendRequest(
        "getCompletions",
        params,
        [this, editor = QPointer<TextEditorWidget>(editor), requestId](
            const Utils::Result<QJsonObject> &result, int errorCode) {
            // Replies to requests which have been replaced are of no interest.
            if (!editor || m_runningRequests.value(editor).id != requestId)
                return;
            if (!result) {
                m_runningRequests.remove(editor);
                m_nextEdits->completionSettled(editor);
                if (errorCode != cancelledErrorCode)
                    qCWarning(copilotClientLog) << result.error();
                return;
            }
            finishRequest(completionsFromJson(*result), requestId, editor);
        });
}

// Holds the reply back until it is due. The request stays running until then, so
// that whatever cancels it also discards the reply.
void CopilotClient::finishRequest(const Completions &result,
                                  int requestId,
                                  TextEditorWidget *editor)
{
    const QDeadlineTimer showAt = m_runningRequests.value(editor).showAt;
    if (!showAt.hasExpired()) {
        QTimer::singleShot(showAt.remainingTime(),
                           Qt::PreciseTimer,
                           this,
                           [this, result, requestId, editor = QPointer<TextEditorWidget>(editor)] {
                               if (editor && m_runningRequests.value(editor).id == requestId)
                                   finishRequest(result, requestId, editor);
                           });
        return;
    }
    handleCompletions(result, m_runningRequests.take(editor), editor);
    m_nextEdits->completionSettled(editor);
}

bool CopilotClient::isStillAt(TextEditorWidget *editor, const RunningRequest &request) const
{
    const MultiTextCursor cursors = editor->multiTextCursor();
    return !cursors.hasMultipleCursors() && !cursors.hasSelection()
           && editor->document()->revision() == request.revision
           && cursors.mainCursor().position()
                  == positionInDocument(request.position, editor->document());
}

static QList<TextSuggestion::Data> toSuggestions(const Completions &completions,
                                                 QTextDocument *document,
                                                 QHash<QString, QString> &ids)
{
    auto toTextPos = [](const TextPos &pos) {
        return Text::Position{pos.line + 1, pos.character};
    };

    QList<TextSuggestion::Data> suggestions;
    for (const Completion &c : completions.completions) {
        QString completionText = c.text;
        // Do not remove trailing whitespaces for multi-line replacements.
        if (c.range.start.line == c.range.end.line) {
            while (!completionText.isEmpty() && completionText.back().isSpace())
                completionText.chop(1);
        }
        if (completionText.trimmed().isEmpty())
            continue;

        // TextSuggestion replaces the whole block with Data.text when applied
        // and draws the replacement document in place of the block, so the
        // text must contain the full line: prefix before the range, the
        // completion, and the suffix after the range. The range starts at
        // the beginning of the line so that filtering while typing compares
        // against the line prefix.
        QString text = completionText;
        Text::Range range{toTextPos(c.range.start), toTextPos(c.range.end)};
        if (c.range.start.line == c.range.end.line) {
            const QTextBlock block = document->findBlockByNumber(c.range.start.line);
            if (block.isValid()) {
                const QString blockText = block.text();
                text = blockText.left(c.range.start.character) + completionText
                       + blockText.mid(c.range.end.character);
                range.begin = {c.range.start.line + 1, 0};
            }
        }
        ids.insert(text, c.uuid);
        suggestions.append({range, toTextPos(c.position), text});
    }
    return suggestions;
}

static int indexOfText(const QList<TextSuggestion::Data> &suggestions, const QString &text)
{
    return Utils::indexOf(suggestions, [&text](const TextSuggestion::Data &suggestion) {
        return suggestion.text == text;
    });
}

void CopilotClient::showSuggestions(TextEditorWidget *editor,
                                    const QList<TextSuggestion::Data> &suggestions,
                                    int current)
{
    editor->insertSuggestion(
        std::make_unique<CyclicSuggestion>(suggestions, editor->document(), current));
    if (!editor->currentSuggestion())
        return;
    const QString uuid = m_suggestionIds.value(editor).value(suggestions.at(current).text);
    if (!uuid.isEmpty())
        sendRequest("suggestionShown", {{"uuid", uuid}});
}

void CopilotClient::handlePartialCompletions(int requestId, const QJsonObject &result)
{
    for (auto it = m_runningRequests.begin(); it != m_runningRequests.end(); ++it) {
        // Alternatives are shown once they are all there.
        if (it->id != requestId || it->kind != RequestKind::Explicit)
            continue;
        TextEditorWidget *editor = it.key();
        const RunningRequest request = it.value();
        if (!isStillAt(editor, request) || editor->suggestionVisible())
            return;
        QHash<QString, QString> ids;
        const auto suggestions
            = toSuggestions(completionsFromJson(result), editor->document(), ids);
        if (suggestions.isEmpty())
            return;
        m_suggestionIds.insert(editor, ids);
        showSuggestions(editor, suggestions, 0);
        m_runningRequests[editor].shown = editor->currentSuggestion();
        return;
    }
}

void CopilotClient::handleCompletions(const Completions &result,
                                      const RunningRequest &request,
                                      TextEditorWidget *editor)
{
    qCDebug(copilotClientLog) << "Received" << result.completions.size() << "completions";

    // The suggestion to be replaced may have been accepted, typed past or
    // dismissed in the meantime.
    if (!isStillAt(editor, request)
        || (request.shown && editor->currentSuggestion() != request.shown)) {
        qCDebug(copilotClientLog) << "Dropping completions: the editor has moved on";
        return;
    }

    QHash<QString, QString> ids;
    QList<TextSuggestion::Data> suggestions = toSuggestions(result, editor->document(), ids);
    if (suggestions.isEmpty())
        return;

    int current = 0;
    auto shown = request.shown ? dynamic_cast<CyclicSuggestion *>(editor->currentSuggestion())
                               : nullptr;
    if (shown) {
        // Keep what is on screen first and add the others.
        QList<TextSuggestion::Data> merged = shown->suggestions();
        const int shownIndex = shown->currentSuggestion();
        if (shownIndex > 0)
            merged.move(shownIndex, 0);
        for (TextSuggestion::Data &suggestion : merged)
            suggestion.position = suggestions.constFirst().position;
        for (const TextSuggestion::Data &suggestion : std::as_const(suggestions)) {
            if (indexOfText(merged, suggestion.text) < 0)
                merged.append(suggestion);
        }
        ids.insert(m_suggestionIds.value(editor));
        suggestions = merged;
        if (request.kind == RequestKind::NextAlternative)
            current = suggestions.size() > 1 ? 1 : 0;
        else if (request.kind == RequestKind::PreviousAlternative)
            current = suggestions.size() - 1;
    }
    m_suggestionIds.insert(editor, ids);
    showSuggestions(editor, suggestions, current);
}

void CopilotClient::cycleSuggestion(TextEditorWidget *editor, Direction direction)
{
    discardConsumedSuggestion(editor);
    auto suggestion = dynamic_cast<CyclicSuggestion *>(editor->currentSuggestion());
    if (!suggestion)
        return;
    const QList<TextSuggestion::Data> suggestions = suggestion->suggestions();
    if (suggestions.size() < 2) {
        requestCompletions(editor,
                           direction == Next ? RequestKind::NextAlternative
                                             : RequestKind::PreviousAlternative);
        return;
    }
    const int step = direction == Next ? 1 : -1;
    const int count = suggestions.size();
    showSuggestions(editor, suggestions, (suggestion->currentSuggestion() + step + count) % count);
}

void CopilotClient::cancelRunningRequest(TextEditorWidget *editor)
{
    const auto it = m_runningRequests.constFind(editor);
    if (it == m_runningRequests.constEnd())
        return;
    const int requestId = it->id;
    m_runningRequests.erase(it);
    sendCancel(requestId);
    m_nextEdits->completionSettled(editor);
}

void CopilotClient::requestListModels(const ModelsHandler &callback)
{
    sendRequest("listModels", {}, [callback](const Utils::Result<QJsonObject> &result, int) {
        if (!result) {
            qCDebug(copilotClientLog) << result.error();
            return;
        }
        QList<std::pair<QString, QString>> models;
        for (const QJsonValue &value : result->value("models").toArray()) {
            const QJsonObject model = value.toObject();
            models.append({model.value("id").toString(), model.value("name").toString()});
        }
        callback(models);
    });
}

void CopilotClient::requestCheckStatus(bool localChecksOnly, const StatusHandler &callback)
{
    sendRequest("checkStatus",
                {{"localChecksOnly", localChecksOnly}},
                [callback](const Utils::Result<QJsonObject> &result, int) {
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
                [callback](const Utils::Result<QJsonObject> &result, int) {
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
                [callback](const Utils::Result<QJsonObject> &result, int) {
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
                [callback](const Utils::Result<QJsonObject> &result, int) {
                    if (!result) {
                        callback(Utils::ResultError(result.error()));
                        return;
                    }
                    callback(statusFromJson(*result));
                });
}

} // namespace CopilotRs::Internal
