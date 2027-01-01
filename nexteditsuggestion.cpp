// Copyright (C) 2026 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#include "nexteditsuggestion.h"

#include "copiloticons.h"
#include "copilottr.h"

#include <coreplugin/actionmanager/actionmanager.h>
#include <coreplugin/actionmanager/command.h>
#include <coreplugin/editormanager/editormanager.h>

#include <texteditor/fontsettings.h>
#include <texteditor/textdocument.h>
#include <texteditor/texteditorconstants.h>

#include <utils/differ.h>
#include <utils/stylehelper.h>
#include <utils/theme/theme.h>

#include <QtWidgets/qapplication.h>
#include <QtWidgets/qscrollbar.h>

#include <QtGui/qaction.h>
#include <QtGui/qevent.h>
#include <QtGui/qpainter.h>
#include <QtGui/qtextlayout.h>
#include <QtGui/qtextobject.h>

#include <algorithm>

using namespace TextEditor;
using namespace Utils;
using namespace Qt::StringLiterals;

namespace CopilotRs::Internal {

constexpr char SELECTION_ID[] = "CopilotRs.NextEdit";
constexpr char MARK_CATEGORY_ID[] = "CopilotRs.NextEdit";

struct Range
{
    int line = 0;
    int column = 0;
    int length = 0;
};

// What differs between the replaced and the new lines.
struct LineChanges
{
    QList<bool> removedLines;
    QList<bool> addedLines;
    QList<Range> removedChars;
    QList<Range> addedChars;
};

// Splits the part of "text" which starts in "line" into one range per line.
static void appendRanges(QList<Range> &ranges, const QString &text, int &line, int &column,
                         bool changed)
{
    const QStringList parts = text.split(u'\n');
    for (int i = 0; i < parts.size(); ++i) {
        if (i > 0) {
            ++line;
            column = 0;
        }
        if (changed && !parts.at(i).isEmpty())
            ranges.append({line, column, int(parts.at(i).size())});
        column += parts.at(i).size();
    }
}

static void diffChars(const QString &removed, int oldLine, const QString &added, int newLine,
                      LineChanges &changes)
{
    Differ differ;
    differ.setDiffMode(Differ::CharMode);
    QList<Diff> left;
    QList<Diff> right;
    Differ::splitDiffList(Differ::cleanupSemantics(differ.diff(removed, added)), &left, &right);
    int column = 0;
    for (const Diff &diff : std::as_const(left)) {
        appendRanges(changes.removedChars, diff.text, oldLine, column, diff.command == Diff::Delete);
    }
    column = 0;
    for (const Diff &diff : std::as_const(right)) {
        appendRanges(changes.addedChars, diff.text, newLine, column, diff.command == Diff::Insert);
    }
}

static LineChanges diffLines(const QStringList &oldLines, const QStringList &newLines)
{
    const auto joined = [](const QStringList &lines) {
        return lines.isEmpty() ? QString() : lines.join(u'\n') + u'\n';
    };
    LineChanges changes;
    changes.removedLines.resize(oldLines.size(), false);
    changes.addedLines.resize(newLines.size(), false);

    // Keeps whole lines together.
    const QList<Diff> diffs = Differ().unifiedDiff(joined(oldLines), joined(newLines));

    int oldLine = 0;
    int newLine = 0;
    QString removed;
    QString added;
    const auto flush = [&] {
        const int removedCount = removed.count(u'\n');
        const int addedCount = added.count(u'\n');
        if (removedCount > 0 && addedCount > 0) {
            diffChars(removed.chopped(1), oldLine - removedCount,
                      added.chopped(1), newLine - addedCount, changes);
        }
        removed.clear();
        added.clear();
    };
    for (const Diff &diff : diffs) {
        const int count = diff.text.count(u'\n');
        if (diff.command == Diff::Equal) {
            flush();
            oldLine += count;
            newLine += count;
        } else if (diff.command == Diff::Delete) {
            for (int i = 0; i < count && oldLine < oldLines.size(); ++i)
                changes.removedLines[oldLine++] = true;
            removed += diff.text;
        } else {
            for (int i = 0; i < count && newLine < newLines.size(); ++i)
                changes.addedLines[newLine++] = true;
            added += diff.text;
        }
    }
    flush();
    return changes;
}

// The new lines, drawn like the text of the editor.
class NextEditWidget final : public QWidget
{
public:
    NextEditWidget(TextEditorWidget *editor,
                   const QStringList &lines,
                   const QList<bool> &added,
                   const QList<Range> &addedChars)
        : m_editor(editor)
        , m_lines(lines)
        , m_added(added)
        , m_addedChars(addedChars)
    {
        setObjectName(u"CopilotRs.NextEditPreview"_s);
        setAttribute(Qt::WA_TransparentForMouseEvents);
        connect(editor->horizontalScrollBar(), &QScrollBar::valueChanged, this, [this] {
            update();
        });
    }

    QSize sizeHint() const override
    {
        return {0, int(m_lines.size()) * lineHeight() + 2 * StyleHelper::SpacingTokens::PaddingVXxs};
    }

    QSize minimumSizeHint() const override { return sizeHint(); }

private:
    int lineHeight() const
    {
        return m_editor ? QFontMetrics(m_editor->font()).lineSpacing() : 0;
    }

    void paintEvent(QPaintEvent *) override
    {
        if (!m_editor)
            return;
        const FontSettingsData &fontSettings = m_editor->textDocument()->fontSettings();
        const QTextCharFormat text = fontSettings.toTextCharFormat(C_TEXT);
        const QTextCharFormat line = fontSettings.toTextCharFormat(C_DIFF_DEST_LINE);
        const QTextCharFormat chars = fontSettings.toTextCharFormat(C_DIFF_DEST_CHAR);

        QPainter painter(this);
        painter.fillRect(rect(), text.background());

        QTextCursor start(m_editor->document());
        const qreal left = m_editor->cursorRect(start).left();
        QTextOption option;
        option.setTabStopDistance(m_editor->tabStopDistance());
        option.setWrapMode(QTextOption::NoWrap);

        int y = StyleHelper::SpacingTokens::PaddingVXxs;
        for (int i = 0; i < m_lines.size(); ++i) {
            if (m_added.at(i) && line.hasProperty(QTextFormat::BackgroundBrush))
                painter.fillRect(QRect(0, y, width(), lineHeight()), line.background());
            QList<QTextLayout::FormatRange> formats;
            for (const Range &range : m_addedChars) {
                if (range.line == i)
                    formats.append({range.column, range.length, chars});
            }
            QTextLayout layout(m_lines.at(i), m_editor->font());
            layout.setTextOption(option);
            layout.setFormats(formats);
            layout.beginLayout();
            layout.createLine();
            layout.endLayout();
            painter.setPen(text.foreground().color());
            layout.draw(&painter, QPointF(left, y));
            y += lineHeight();
        }

        painter.setPen(creatorColor(Theme::SplitterColor));
        painter.drawRect(rect().adjusted(0, 0, -1, -1));
    }

    const QPointer<TextEditorWidget> m_editor;
    const QStringList m_lines;
    const QList<bool> m_added;
    const QList<Range> m_addedChars;
};

NextEditSuggestion::NextEditSuggestion(TextEditorWidget *editor,
                                       const NextEdit &edit,
                                       int revision,
                                       QObject *parent)
    : QObject(parent)
    , m_editor(editor)
    , m_edit(edit)
    , m_revision(revision)
{
    showPreview();
    if (!isLineInView(m_jumpLine))
        m_hintLine = editor->textCursor().blockNumber();
    updateHint();
    editor->installEventFilter(this);
    connect(editor, &TextEditorWidget::cursorPositionChanged, this, [this] {
        updateMark();
        updateHint();
    });
    connect(editor->verticalScrollBar(), &QScrollBar::valueChanged, this, [this] {
        updateHint();
    });
}

NextEditSuggestion::~NextEditSuggestion()
{
    close();
}

void NextEditSuggestion::showPreview()
{
    QTextDocument *document = m_editor->document();
    const int start = m_edit.startLine;
    const int end = m_edit.endLine;

    QStringList oldLines;
    for (int line = start; line < end; ++line)
        oldLines.append(document->findBlockByNumber(line).text());
    LineChanges changes = diffLines(oldLines, m_edit.lines);

    const FontSettingsData &fontSettings = m_editor->textDocument()->fontSettings();
    const QTextCharFormat lineFormat = fontSettings.toTextCharFormat(C_DIFF_SOURCE_LINE);
    const QTextCharFormat charFormat = fontSettings.toTextCharFormat(C_DIFF_SOURCE_CHAR);
    QList<QTextEdit::ExtraSelection> selections;
    for (int i = 0; i < oldLines.size(); ++i) {
        if (!changes.removedLines.at(i))
            continue;
        QTextEdit::ExtraSelection selection;
        selection.cursor = QTextCursor(document->findBlockByNumber(start + i));
        // The editor paints nothing for an empty selection.
        selection.cursor.movePosition(QTextCursor::EndOfBlock, QTextCursor::KeepAnchor);
        selection.format.setBackground(lineFormat.background());
        selections.append(selection);
    }
    for (const Range &range : std::as_const(changes.removedChars)) {
        QTextEdit::ExtraSelection selection;
        const QTextBlock block = document->findBlockByNumber(start + range.line);
        selection.cursor = QTextCursor(block);
        selection.cursor.setPosition(block.position() + range.column);
        selection.cursor.setPosition(block.position() + range.column + range.length,
                                     QTextCursor::KeepAnchor);
        selection.format.setBackground(charFormat.background());
        // The color of the syntax highlighting may not stand out from that.
        selection.format.setForeground(charFormat.hasProperty(QTextFormat::ForegroundBrush)
                                           ? charFormat.foreground()
                                           : fontSettings.toTextCharFormat(C_TEXT).foreground());
        selections.append(selection);
    }
    m_editor->setExtraSelections(SELECTION_ID, selections);

    // The preview goes below the line at "anchor".
    int anchor = end > start ? end - 1 : start - 1;
    QStringList shown = m_edit.lines;
    QList<bool> added = changes.addedLines;
    if (anchor < 0) {
        // Nothing is above the first line, so show that one below the new ones.
        anchor = 0;
        shown.append(document->firstBlock().text());
        added.append(false);
    }
    if (!m_edit.lines.isEmpty()) {
        auto widget = new NextEditWidget(m_editor, shown, added, changes.addedChars);
        m_embedded = m_editor->insertWidget(widget,
                                            document->findBlockByNumber(anchor).position());
    }

    if (end > start) {
        const int first = std::max<qsizetype>(0, changes.removedLines.indexOf(true));
        m_jumpLine = start + first;
        m_jumpColumn = oldLines.at(first).size();
        for (const Range &range : std::as_const(changes.removedChars)) {
            if (range.line == first) {
                m_jumpColumn = range.column;
                break;
            }
        }
    } else {
        m_jumpLine = std::max(0, start - 1);
        m_jumpColumn = start > 0 ? document->findBlockByNumber(m_jumpLine).text().size() : 0;
    }

    m_mark = createMark(end > start ? start : std::max(0, start - 1));
    updateMark();
}

std::unique_ptr<TextMark> NextEditSuggestion::createMark(int line) const
{
    auto mark = std::make_unique<TextMark>(m_editor->textDocument(),
                                           line + 1,
                                           TextMarkCategory{Tr::tr("Copilot Next Edit"),
                                                            MARK_CATEGORY_ID});
    mark->setIcon(COPILOT_ICON.icon());
    // Not one of the colors marking diagnostics, which are sent along with requests.
    mark->setColor(Theme::Bookmarks_TextMarkColor);
    return mark;
}

void NextEditSuggestion::close()
{
    m_hintLine = -1;
    m_hint.reset();
    m_mark.reset();
    m_embedded.reset();
    if (m_editor)
        m_editor->setExtraSelections(SELECTION_ID, {});
}

bool NextEditSuggestion::isCursorAtEdit() const
{
    const int line = m_editor->textCursor().blockNumber();
    // An insertion is between two lines.
    const int first = m_edit.endLine > m_edit.startLine ? m_edit.startLine : m_edit.startLine - 1;
    const int last = m_edit.endLine > m_edit.startLine ? m_edit.endLine - 1 : m_edit.startLine;
    return line >= first && line <= last;
}

bool NextEditSuggestion::isLineInView(int line) const
{
    return line >= m_editor->firstVisibleBlockNumber()
           && line <= m_editor->lastVisibleBlockNumber();
}

void NextEditSuggestion::updateHint()
{
    if (!m_mark || !m_editor)
        return;
    if (m_editor->textCursor().blockNumber() != m_hintLine)
        m_hintLine = -1;
    if (m_hintLine < 0 || isLineInView(m_jumpLine)) {
        m_hint.reset();
    } else if (!m_hint) {
        m_hint = createMark(m_hintLine);
        m_hint->setLineAnnotation(
            Tr::tr("Next edit in line %1: press Tab to go there, Esc to dismiss")
                .arg(m_jumpLine + 1));
        m_hint->updateMarker();
    }
}

void NextEditSuggestion::updateMark()
{
    if (!m_mark || !m_editor)
        return;
    QString text;
    if (!isCursorAtEdit())
        text = Tr::tr("Next edit: press Tab to go there");
    else if (m_edit.lines.isEmpty())
        text = Tr::tr("Next edit: press Tab to delete, Esc to dismiss");
    else
        text = Tr::tr("Next edit: press Tab to apply, Esc to dismiss");
    m_mark->setLineAnnotation(text);
    m_mark->updateMarker();
}

// FakeVim shows a block cursor by overwriting outside of its insert mode.
static bool isFakeVimEnabled()
{
    const Core::Command *command = Core::ActionManager::command("TextEditor.FakeVimHandler");
    return command && command->action()->isChecked();
}

// Whether the key does not have a more pressing meaning.
bool NextEditSuggestion::takesKey(const QKeyEvent *event) const
{
    const bool tab = event->key() == Qt::Key_Tab;
    if ((!tab && event->key() != Qt::Key_Escape) || event->modifiers() != Qt::NoModifier)
        return false;
    if (!m_editor || m_editor->isReadOnly() || m_editor->suggestionVisible()
        || QApplication::activePopupWidget()) {
        return false;
    }
    // Do not act on what cannot be seen.
    if (!isLineInView(m_jumpLine) && !(m_hint && isLineInView(m_hintLine)))
        return false;
    bool snippetMode = false;
    m_editor->inSnippetMode(&snippetMode);
    const MultiTextCursor cursor = m_editor->multiTextCursor();
    if (snippetMode || cursor.hasMultipleCursors() || (tab && cursor.hasSelection()))
        return false;
    return !(m_editor->overwriteMode() && isFakeVimEnabled());
}

bool NextEditSuggestion::eventFilter(QObject *watched, QEvent *event)
{
    const QEvent::Type type = event->type();
    if (watched != m_editor || (type != QEvent::ShortcutOverride && type != QEvent::KeyPress))
        return false;
    const auto keyEvent = static_cast<QKeyEvent *>(event);
    if (!m_mark || !takesKey(keyEvent))
        return false;
    // Esc has to reach FakeVim too, which leaves its insert mode with it.
    const bool passOn = keyEvent->key() == Qt::Key_Escape && isFakeVimEnabled();
    if (type == QEvent::ShortcutOverride) {
        if (passOn)
            return false;
        keyEvent->accept();
        return true;
    }
    if (keyEvent->key() == Qt::Key_Escape) {
        close();
        emit dismissed();
        return !passOn;
    }
    if (isCursorAtEdit() && isLineInView(m_jumpLine))
        apply();
    else
        jumpToEdit();
    return true;
}

void NextEditSuggestion::jumpToEdit()
{
    Core::EditorManager::addCurrentPositionToNavigationHistory();
    m_editor->gotoLine(m_jumpLine + 1, m_jumpColumn);
}

void NextEditSuggestion::apply()
{
    QTextDocument *document = m_editor->document();
    const int start = m_edit.startLine;
    const int end = m_edit.endLine;
    if (document->revision() != m_revision || end > document->blockCount())
        return;
    close();
    emit applied();

    const QString text = m_edit.lines.join(u'\n');
    const auto endOf = [document](int line) {
        const QTextBlock block = document->findBlockByNumber(line);
        return block.position() + block.length() - 1;
    };
    QTextCursor cursor(document);
    cursor.beginEditBlock();
    if (m_edit.lines.isEmpty()) {
        // Remove the line breaks along with the lines.
        if (end < document->blockCount()) {
            cursor.setPosition(document->findBlockByNumber(start).position());
            cursor.setPosition(document->findBlockByNumber(end).position(),
                               QTextCursor::KeepAnchor);
        } else {
            cursor.setPosition(start > 0 ? endOf(start - 1) : 0);
            cursor.setPosition(endOf(end - 1), QTextCursor::KeepAnchor);
        }
        cursor.removeSelectedText();
        cursor.movePosition(QTextCursor::StartOfBlock);
    } else if (end > start) {
        cursor.setPosition(document->findBlockByNumber(start).position());
        cursor.setPosition(endOf(end - 1), QTextCursor::KeepAnchor);
        cursor.insertText(text);
    } else if (start < document->blockCount()) {
        cursor.setPosition(document->findBlockByNumber(start).position());
        cursor.insertText(text + u'\n');
        cursor.movePosition(QTextCursor::PreviousCharacter);
    } else {
        cursor.movePosition(QTextCursor::End);
        cursor.insertText(u'\n' + text);
    }
    cursor.endEditBlock();
    m_editor->setTextCursor(cursor);
    m_editor->ensureCursorVisible();
}

} // namespace CopilotRs::Internal
