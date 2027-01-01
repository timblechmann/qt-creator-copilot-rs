// Copyright (C) 2023 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0-only WITH Qt-GPL-exception-1.0

#include "copilotclient.h"
#include "copilotconstants.h"
#include "copiloticons.h"
#include "copilotsettings.h"
#include "copilottr.h"

#include <coreplugin/actionmanager/actionmanager.h>
#include <coreplugin/icore.h>
#include <coreplugin/statusbarmanager.h>

#include <extensionsystem/iplugin.h>
#include <extensionsystem/pluginmanager.h>
#include <extensionsystem/pluginspec.h>

#include <projectexplorer/projectmanager.h>

#include <texteditor/texteditor.h>

#include <QtWidgets/qtoolbutton.h>

#include <QtGui/qaction.h>

#include <QtCore/qpointer.h>

using namespace Utils;
using namespace Core;
using namespace ProjectExplorer;
using namespace Qt::StringLiterals;

namespace CopilotRs::Internal {

static bool copilotEnabled()
{
    return settings().enableCopilot() || isCopilotEnabledByProject();
}

static FilePath copilotAgentPath(ExtensionSystem::IPlugin *plugin)
{
    if (auto *spec = ExtensionSystem::PluginManager::specForPlugin(plugin)) {
        const FilePath agent
            = spec->location().pathAppended(u"qtc-copilotrs-agent"_s).withExecutableSuffix();
        if (agent.isExecutableFile())
            return agent;
    }
    return Core::ICore::libexecPath(u"qtc-copilotrs-agent"_s).withExecutableSuffix();
}

class CopilotRsPlugin final : public ExtensionSystem::IPlugin
{
    Q_OBJECT
    Q_PLUGIN_METADATA(IID "org.qt-project.Qt.QtCreatorPlugin" FILE "CopilotRs.json")

public:
    void initialize() final
    {
        ActionBuilder requestAction(this,  Constants::COPILOT_REQUEST_SUGGESTION);
        requestAction.setText(Tr::tr("Request Copilot Suggestion"));
        requestAction.setToolTip(Tr::tr(
            "Request Copilot suggestion at the current editor's cursor position."));
        requestAction.addOnTriggered(this, [this] {
            if (auto editor = TextEditor::TextEditorWidget::currentTextEditorWidget()) {
                if (m_client && m_client->reachable()) {
                    m_client->requestCompletions(editor, CopilotClient::RequestKind::Explicit);
                    m_client->requestNextEdit(editor);
                }
            }
        });

        ActionBuilder nextSuggestionAction(this, Constants::COPILOT_NEXT_SUGGESTION);
        nextSuggestionAction.setText(Tr::tr("Show Next Copilot Suggestion"));
        nextSuggestionAction.setToolTip(Tr::tr(
            "Cycles through the received Copilot Suggestions showing the next available Suggestion."));
        nextSuggestionAction.addOnTriggered(this, [this] {
            cycleSuggestion(CopilotClient::Next);
        });

        ActionBuilder previousSuggestionAction(this, Constants::COPILOT_PREVIOUS_SUGGESTION);
        previousSuggestionAction.setText(Tr::tr("Show Previous Copilot Suggestion"));
        previousSuggestionAction.setToolTip(Tr::tr("Cycles through the received Copilot Suggestions "
                                                   "showing the previous available Suggestion."));
        previousSuggestionAction.addOnTriggered(this, [this] {
            cycleSuggestion(CopilotClient::Previous);
        });

        ActionBuilder disableAction(this, Constants::COPILOT_DISABLE);
        disableAction.setText(Tr::tr("Disable Copilot"));
        disableAction.setToolTip(Tr::tr("Disable Copilot."));
        disableAction.addOnTriggered(this, [] {
            settings().enableCopilot.setValue(false);
            settings().apply();
            settings().writeSettings();
        });

        ActionBuilder enableAction(this, Constants::COPILOT_ENABLE);
        enableAction.setText(Tr::tr("Enable Copilot"));
        enableAction.setToolTip(Tr::tr("Enable Copilot."));
        enableAction.addOnTriggered(this, [] {
            settings().enableCopilot.setValue(true);
            settings().apply();
            settings().writeSettings();
        });

        ActionBuilder toggleAction(this, Constants::COPILOT_TOGGLE);
        toggleAction.setText(Tr::tr("Toggle Copilot"));
        toggleAction.setCheckable(true);
        toggleAction.setChecked(settings().enableCopilot());
        toggleAction.setIcon(COPILOT_ICON.icon());
        toggleAction.addOnTriggered(this, [](bool checked) {
            settings().enableCopilot.setValue(checked);
            settings().apply();
            settings().writeSettings();
        });

        QAction *toggleAct = toggleAction.contextAction();
        QAction *requestAct = requestAction.contextAction();
        auto updateActions = [toggleAct, requestAct] {
            const bool enabled = settings().enableCopilot();
            toggleAct->setToolTip(enabled ? Tr::tr("Disable Copilot.") : Tr::tr("Enable Copilot."));
            toggleAct->setChecked(enabled);
            requestAct->setEnabled(enabled);
        };

        settings().enableCopilot.addOnChanged(this, updateActions);

        updateActions();

        auto toggleButton = new QToolButton;
        toggleButton->setDefaultAction(toggleAction.contextAction());
        StatusBarManager::addStatusBarWidget(toggleButton, StatusBarManager::RightCorner);

        setupCopilotSettings();
    }

    bool delayedInitialize() final
    {
        restartClient();

        connect(&settings(), &AspectContainer::applied, this, &CopilotRsPlugin::restartClient);
        connect(ProjectManager::instance(), &ProjectManager::projectAdded,
                this, &CopilotRsPlugin::updateClient);
        connect(ProjectManager::instance(), &ProjectManager::projectRemoved,
                this, &CopilotRsPlugin::updateClient);

        return true;
    }

    void restartClient()
    {
        if (m_client) {
            setSharedCopilotClient(nullptr);
            m_client->shutdown();
            m_client->deleteLater();
            m_client = nullptr;
        }

        const FilePath agent = copilotAgentPath(this);
        if (!copilotEnabled() || !agent.isExecutableFile())
            return;
        m_client = new CopilotClient(agent, this);
        setSharedCopilotClient(m_client);
        m_client->start();
    }

    void updateClient()
    {
        if (m_client.isNull() == copilotEnabled())
            restartClient();
    }

    ShutdownFlag aboutToShutdown() final
    {
        if (!m_client)
            return SynchronousShutdown;
        connect(m_client, &CopilotClient::finished, this, &IPlugin::asynchronousShutdownFinished);
        m_client->shutdown();
        return AsynchronousShutdown;
    }

private:
    void cycleSuggestion(CopilotClient::Direction direction)
    {
        auto editor = TextEditor::TextEditorWidget::currentTextEditorWidget();
        if (editor && m_client && m_client->reachable())
            m_client->cycleSuggestion(editor, direction);
    }

    QPointer<CopilotClient> m_client;
};

} // CopilotRs::Internal

#include "copilotrsplugin.moc"
