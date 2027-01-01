// Copyright (C) 2026 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#include "copilotcontext.h"

#include <texteditor/textdocument.h>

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

} // namespace CopilotRs::Internal
