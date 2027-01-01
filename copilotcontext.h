// Copyright (C) 2026 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#pragma once

#include <QString>

namespace TextEditor { class TextDocument; }

namespace CopilotRs::Internal {

// The language identifier the service knows the document's language by.
QString languageIdFor(const TextEditor::TextDocument *document);

} // namespace CopilotRs::Internal
