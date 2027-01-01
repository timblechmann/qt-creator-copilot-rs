// Copyright (C) 2026 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#pragma once

#include <texteditor/texteditor.h>
#include <texteditor/textmark.h>

#include <QtCore/qpointer.h>

#include <memory>

namespace CopilotRs::Internal {

// Replaces the lines startLine..endLine (exclusive, 0-based) with "lines".
struct NextEdit
{
    QString id;
    int startLine = 0;
    int endLine = 0;
    QStringList lines;
};

// Previews a next edit in an editor and takes Tab and Esc while doing so. If the
// edit is out of view, a hint at the cursor's line says so.
class NextEditSuggestion final : public QObject
{
    Q_OBJECT

public:
    // "revision" is the one of the document the edit was computed for.
    NextEditSuggestion(TextEditor::TextEditorWidget *editor,
                       const NextEdit &edit,
                       int revision,
                       QObject *parent);
    ~NextEditSuggestion() override;

    NextEdit edit() const { return m_edit; }
    bool eventFilter(QObject *watched, QEvent *event) override;
    // Removes the preview at once; Tab and Esc are left alone from then on.
    void close();

signals:
    void dismissed();
    // Emitted before the document is changed.
    void applied();

private:
    bool takesKey(const QKeyEvent *event) const;
    bool isCursorAtEdit() const;
    bool isLineInView(int line) const;
    std::unique_ptr<TextEditor::TextMark> createMark(int line) const;
    void updateHint();
    void showPreview();
    void updateMark();
    void jumpToEdit();
    void apply();

    const QPointer<TextEditor::TextEditorWidget> m_editor;
    const NextEdit m_edit;
    const int m_revision;
    std::unique_ptr<TextEditor::TextMark> m_mark;
    std::unique_ptr<TextEditor::TextMark> m_hint;
    // The cursor's line when the edit was shown out of view, -1 once it is left.
    int m_hintLine = -1;
    std::unique_ptr<TextEditor::EmbeddedWidgetInterface> m_embedded;
    // Where Tab jumps to.
    int m_jumpLine = 0;
    int m_jumpColumn = 0;
};

} // namespace CopilotRs::Internal
