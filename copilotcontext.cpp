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

#include <QtGui/qtextdocumentfragment.h>

#include <QtCore/qjsonobject.h>

#include <algorithm>
#include <cstdlib>

using namespace ProjectExplorer;
using namespace TextEditor;
using namespace Utils;
using namespace Qt::StringLiterals;

namespace CopilotRs::Internal {

struct Language
{
    QLatin1StringView key;
    QLatin1StringView id;
};

static const Language fileNames[] = {
    {"CMakeLists.txt"_L1, "cmake"_L1},
    {"Dockerfile"_L1, "dockerfile"_L1},
    {"Makefile"_L1, "makefile"_L1},
};

static const Language mimeTypes[] = {
    {"application/javascript"_L1, "javascript"_L1},
    {"application/json"_L1, "json"_L1},
    {"application/x-shellscript"_L1, "shellscript"_L1},
    {"application/xml"_L1, "xml"_L1},
    {"application/yaml"_L1, "yaml"_L1},
    {"text/css"_L1, "css"_L1},
    {"text/html"_L1, "html"_L1},
    {"text/javascript"_L1, "javascript"_L1},
    {"text/markdown"_L1, "markdown"_L1},
    {"text/rust"_L1, "rust"_L1},
    {"text/vnd.qt.linguist"_L1, "xml"_L1},
    {"text/vnd.trolltech.linguist"_L1, "xml"_L1},
    {"text/x-c++hdr"_L1, "cpp"_L1},
    {"text/x-c++src"_L1, "cpp"_L1},
    {"text/x-chdr"_L1, "cpp"_L1},
    {"text/x-cmake"_L1, "cmake"_L1},
    {"text/x-csrc"_L1, "c"_L1},
    {"text/x-go"_L1, "go"_L1},
    {"text/x-java"_L1, "java"_L1},
    {"text/x-lua"_L1, "lua"_L1},
    {"text/x-makefile"_L1, "makefile"_L1},
    {"text/x-objc++src"_L1, "objective-cpp"_L1},
    {"text/x-objcsrc"_L1, "objective-c"_L1},
    {"text/x-python"_L1, "python"_L1},
    {"text/x-python3"_L1, "python"_L1},
    {"text/x-qml"_L1, "qml"_L1},
    {"text/x-yaml"_L1, "yaml"_L1},
};

static const Language suffixes[] = {
    {"bash"_L1, "shellscript"_L1},
    {"c"_L1, "c"_L1},
    {"cc"_L1, "cpp"_L1},
    {"cmake"_L1, "cmake"_L1},
    {"cpp"_L1, "cpp"_L1},
    {"cu"_L1, "cuda-cpp"_L1},
    {"cxx"_L1, "cpp"_L1},
    {"go"_L1, "go"_L1},
    {"h"_L1, "cpp"_L1},
    {"hh"_L1, "cpp"_L1},
    {"hpp"_L1, "cpp"_L1},
    {"hxx"_L1, "cpp"_L1},
    {"java"_L1, "java"_L1},
    {"js"_L1, "javascript"_L1},
    {"json"_L1, "json"_L1},
    {"jsx"_L1, "javascriptreact"_L1},
    {"m"_L1, "objective-c"_L1},
    {"md"_L1, "markdown"_L1},
    {"mjs"_L1, "javascript"_L1},
    {"mm"_L1, "objective-cpp"_L1},
    {"pri"_L1, "qmake"_L1},
    {"prf"_L1, "qmake"_L1},
    {"pro"_L1, "qmake"_L1},
    {"py"_L1, "python"_L1},
    // Qbs files use QML syntax.
    {"qbs"_L1, "qml"_L1},
    {"qml"_L1, "qml"_L1},
    {"qrc"_L1, "xml"_L1},
    {"rs"_L1, "rust"_L1},
    {"sh"_L1, "shellscript"_L1},
    {"ts"_L1, "typescript"_L1},
    {"tsx"_L1, "typescriptreact"_L1},
    {"ui"_L1, "xml"_L1},
    {"yaml"_L1, "yaml"_L1},
    {"yml"_L1, "yaml"_L1},
    {"zsh"_L1, "shellscript"_L1},
};

template<int N>
static QString lookup(const Language (&table)[N], const QString &key)
{
    for (const Language &language : table) {
        if (key == language.key)
            return QString(language.id);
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
    return id.isEmpty() ? u"plaintext"_s : id;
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
        return u"error"_s;
    case Theme::CodeModel_Warning_TextMarkColor:
    case Theme::ProjectExplorer_TaskWarn_TextMarkColor:
        return u"warning"_s;
    case Theme::CodeModel_Info_TextMarkColor:
        return u"information"_s;
    case Theme::IconsDisabledColor:
        // Outdated by an edit until the code model has caught up, which is the
        // usual state while typing. Only the priority is left of the severity.
        if (mark->priority() == TextMark::HighPriority)
            return u"error"_s;
        return mark->priority() == TextMark::NormalPriority ? u"warning"_s : u"problem"_s;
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
    const QString body = toolTip.mid(std::max<qsizetype>(0, toolTip.indexOf(u"<code"_s)));
    return QTextDocumentFragment::fromHtml(body).toPlainText().section(u'\n', 0, 0).trimmed();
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
        const int distance = std::abs(mark->lineNumber() - 1 - cursorLine);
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
            QJsonObject{{u"line"_s, d.line}, {u"severity"_s, d.severity}, {u"message"_s, d.message}});
    }
    return result;
}

static QStringList counterpartSuffixes(const QString &suffix)
{
    static const QStringList headers{u"h"_s, u"hpp"_s, u"hh"_s, u"hxx"_s, u"h++"_s};
    static const QStringList
        sources{u"cpp"_s, u"c"_s, u"cc"_s, u"cxx"_s, u"c++"_s, u"m"_s, u"mm"_s, u"cu"_s};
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
        names.append(filePath.completeBaseName() + u'.' + suffix);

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
