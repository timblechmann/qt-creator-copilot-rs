// Copyright (C) 2026 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#pragma once

#include <utils/filepath.h>

#include <QtCore/qdatetime.h>
#include <QtCore/qhash.h>
#include <QtCore/qjsonarray.h>
#include <QtCore/qstring.h>

namespace TextEditor { class TextDocument; }

namespace CopilotRs::Internal {

// The language identifier the service knows the document's language by.
QString languageIdFor(const TextEditor::TextDocument *document);

// Relative to the project directory, or just the file name outside of it.
QString relativePathFor(const Utils::FilePath &filePath);

// The diagnostics shown close to the 0-based cursor line.
QJsonArray diagnosticsNear(const TextEditor::TextDocument *document, int cursorLine);

class CounterpartFinder
{
public:
    // The header belonging to a source file or the other way round.
    Utils::FilePath counterpart(const Utils::FilePath &filePath);
    QString contents(const Utils::FilePath &filePath);
    // To be called when files may have appeared.
    void invalidate() { m_counterparts.clear(); }

private:
    struct Contents
    {
        QDateTime modified;
        QString text;
    };
    QHash<Utils::FilePath, Utils::FilePath> m_counterparts;
    QHash<Utils::FilePath, Contents> m_contents;
};

} // namespace CopilotRs::Internal
