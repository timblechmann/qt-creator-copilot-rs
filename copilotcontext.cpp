// Copyright (C) 2026 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#include "copilotcontext.h"

#include <coreplugin/editormanager/documentmodel.h>
#include <coreplugin/idocument.h>

#include <projectexplorer/project.h>
#include <projectexplorer/projectmanager.h>

#include <texteditor/textdocument.h>
#include <texteditor/textmark.h>

#include <utils/theme/theme.h>

#include <QJsonObject>
#include <QTextDocumentFragment>

#include <algorithm>

using namespace ProjectExplorer;
using namespace TextEditor;
using namespace Utils;

namespace CopilotRs::Internal {

struct Language
{
    const char *key;
    const char *id;
};

static const Language fileNames[] = {
    {"CMakeLists.txt", "cmake"},
    {"Dockerfile", "dockerfile"},
    {"Makefile", "makefile"},
};

static const Language mimeTypes[] = {
    {"application/javascript", "javascript"},
    {"application/json", "json"},
    {"application/x-shellscript", "shellscript"},
    {"application/xml", "xml"},
    {"application/yaml", "yaml"},
    {"text/css", "css"},
    {"text/html", "html"},
    {"text/javascript", "javascript"},
    {"text/markdown", "markdown"},
    {"text/rust", "rust"},
    {"text/vnd.qt.linguist", "xml"},
    {"text/vnd.trolltech.linguist", "xml"},
    {"text/x-c++hdr", "cpp"},
    {"text/x-c++src", "cpp"},
    {"text/x-chdr", "cpp"},
    {"text/x-cmake", "cmake"},
    {"text/x-csrc", "c"},
    {"text/x-go", "go"},
    {"text/x-java", "java"},
    {"text/x-lua", "lua"},
    {"text/x-makefile", "makefile"},
    {"text/x-objc++src", "objective-cpp"},
    {"text/x-objcsrc", "objective-c"},
    {"text/x-python", "python"},
    {"text/x-python3", "python"},
    {"text/x-qml", "qml"},
    {"text/x-yaml", "yaml"},
};

static const Language suffixes[] = {
    {"bash", "shellscript"}, {"c", "c"},           {"cc", "cpp"},         {"cmake", "cmake"},
    {"cpp", "cpp"},          {"cu", "cuda-cpp"},   {"cxx", "cpp"},        {"go", "go"},
    {"h", "cpp"},            {"hh", "cpp"},        {"hpp", "cpp"},        {"hxx", "cpp"},
    {"java", "java"},        {"js", "javascript"}, {"json", "json"},      {"jsx", "javascriptreact"},
    {"m", "objective-c"},    {"md", "markdown"},   {"mjs", "javascript"}, {"mm", "objective-cpp"},
    {"pri", "qmake"},        {"prf", "qmake"},     {"pro", "qmake"},      {"py", "python"},
    // Qbs files use QML syntax.
    {"qbs", "qml"},          {"qml", "qml"},       {"qrc", "xml"},        {"rs", "rust"},
    {"sh", "shellscript"},   {"ts", "typescript"}, {"tsx", "typescriptreact"},
    {"ui", "xml"},           {"yaml", "yaml"},     {"yml", "yaml"},       {"zsh", "shellscript"},
};

template<int N>
static QString lookup(const Language (&table)[N], const QString &key)
{
    for (const Language &language : table) {
        if (key == QLatin1String(language.key))
            return QLatin1String(language.id);
    }
    return {};
}

QString languageIdFor(const TextDocument *document)
{
    const FilePath filePath = document->filePath();
    QString id = lookup(fileNames, filePath.fileName());
    if (id.isEmpty())
        id = lookup(mimeTypes, document->mimeType());
    if (id.isEmpty())
        id = lookup(suffixes, filePath.suffix().toLower());
    return id.isEmpty() ? QString("plaintext") : id;
}

QString relativePathFor(const FilePath &filePath)
{
    if (const Project *project = ProjectManager::projectForFile(filePath)) {
        const QString relative
            = filePath.relativeChildPath(project->projectDirectory()).path();
        if (!relative.isEmpty())
            return relative;
    }
    return filePath.fileName();
}

static QString severityFor(const TextMark *mark)
{
    // Only diagnostics use these colors, other marks like bookmarks or
    // breakpoints do not.
    const std::optional<Theme::Color> color = mark->color();
    if (!color)
        return {};
    switch (*color) {
    case Theme::CodeModel_Error_TextMarkColor:
    case Theme::ProjectExplorer_TaskError_TextMarkColor:
        return "error";
    case Theme::CodeModel_Warning_TextMarkColor:
    case Theme::ProjectExplorer_TaskWarn_TextMarkColor:
        return "warning";
    case Theme::CodeModel_Info_TextMarkColor:
        return "information";
    case Theme::IconsDisabledColor:
        // Outdated by an edit until the code model has caught up, which is the
        // usual state while typing. Only the priority is left of the severity.
        if (mark->priority() == TextMark::HighPriority)
            return "error";
        return mark->priority() == TextMark::NormalPriority ? "warning" : "problem";
    default:
        return {};
    }
}

static QString messageFor(const TextMark *mark)
{
    const QString annotation = mark->lineAnnotation();
    const std::optional<Theme::Color> color = mark->color();
    if (!annotation.isEmpty()
        || (color != Theme::ProjectExplorer_TaskError_TextMarkColor
            && color != Theme::ProjectExplorer_TaskWarn_TextMarkColor)) {
        return annotation;
    }
    // Build issues have their text in the tool tip only, after a heading. The
    // first line is the message, the others are details with absolute paths.
    const QString toolTip = mark->toolTip();
    const QString body = toolTip.mid(qMax(0, toolTip.indexOf("<code")));
    return QTextDocumentFragment::fromHtml(body).toPlainText().section('\n', 0, 0).trimmed();
}

QJsonArray diagnosticsNear(const TextDocument *document, int cursorLine)
{
    constexpr int maxDistance = 50;
    constexpr int maxCount = 10;

    struct Diagnostic
    {
        int distance;
        int priority;
        int line;
        QString severity;
        QString message;
    };
    QList<Diagnostic> diagnostics;
    for (const TextMark *mark : document->marks()) {
        const int distance = qAbs(mark->lineNumber() - 1 - cursorLine);
        const QString severity = severityFor(mark);
        const QString message = messageFor(mark);
        if (distance <= maxDistance && !severity.isEmpty() && !message.isEmpty())
            diagnostics.append(
                {distance, mark->priority(), mark->lineNumber(), severity, message});
    }
    std::stable_sort(diagnostics.begin(), diagnostics.end(), [](const auto &a, const auto &b) {
        return a.distance != b.distance ? a.distance < b.distance : a.priority > b.priority;
    });

    QJsonArray result;
    for (const Diagnostic &d : diagnostics.mid(0, maxCount)) {
        result.append(
            QJsonObject{{"line", d.line}, {"severity", d.severity}, {"message", d.message}});
    }
    return result;
}

static QStringList counterpartSuffixes(const QString &suffix)
{
    static const QStringList headers{"h", "hpp", "hh", "hxx", "h++"};
    static const QStringList sources{"cpp", "c", "cc", "cxx", "c++", "m", "mm", "cu"};
    const QString lower = suffix.toLower();
    if (headers.contains(lower))
        return sources;
    if (sources.contains(lower))
        return headers;
    return {};
}

static int commonPrefixLength(const FilePath &a, const FilePath &b)
{
    const QString left = a.path();
    const QString right = b.path();
    int length = 0;
    while (length < left.size() && length < right.size() && left.at(length) == right.at(length))
        ++length;
    return length;
}

static FilePath findCounterpart(const FilePath &filePath)
{
    const QStringList suffixList = counterpartSuffixes(filePath.suffix());
    // Looking around on a remote device would block for too long.
    if (suffixList.isEmpty() || !filePath.isLocal())
        return {};

    QStringList names;
    for (const QString &suffix : suffixList)
        names.append(filePath.completeBaseName() + '.' + suffix);

    for (const QString &name : std::as_const(names)) {
        const FilePath sibling = filePath.parentDir().pathAppended(name);
        if (sibling.exists())
            return sibling;
    }

    FilePath best;
    const auto consider = [&](const FilePath &candidate) {
        if (names.contains(candidate.fileName())
            && (best.isEmpty()
                || commonPrefixLength(candidate, filePath)
                       > commonPrefixLength(best, filePath))) {
            best = candidate;
        }
    };
    for (const Core::IDocument *document : Core::DocumentModel::openedDocuments())
        consider(document->filePath());
    if (best.isEmpty()) {
        if (const Project *project = ProjectManager::projectForFile(filePath)) {
            for (const FilePath &file : project->files(Project::SourceFiles))
                consider(file);
        }
    }
    return best;
}

FilePath CounterpartFinder::counterpart(const FilePath &filePath)
{
    auto it = m_counterparts.constFind(filePath);
    if (it == m_counterparts.constEnd())
        it = m_counterparts.insert(filePath, findCounterpart(filePath));
    return it.value();
}

QString CounterpartFinder::contents(const FilePath &filePath)
{
    constexpr qint64 maxSize = 64 * 1024;

    const QDateTime modified = filePath.lastModified();
    Contents &cached = m_contents[filePath];
    if (cached.modified != modified) {
        const Result<QByteArray> data = filePath.fileContents(maxSize);
        cached = {modified, data ? QString::fromUtf8(*data) : QString()};
    }
    return cached.text;
}

} // namespace CopilotRs::Internal
