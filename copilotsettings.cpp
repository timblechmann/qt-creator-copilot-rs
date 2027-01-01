// Copyright (C) 2023 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#include "copilotsettings.h"

#include "authwidget.h"
#include "copilotclient.h"
#include "copilotconstants.h"
#include "copilottr.h"

#include <coreplugin/coreconstants.h>
#include <coreplugin/dialogs/ioptionspage.h>

#include <projectexplorer/project.h>
#include <projectexplorer/projectmanager.h>
#include <projectexplorer/projectpanelfactory.h>
#include <projectexplorer/projectsettings.h>
#include <projectexplorer/useglobalaspect.h>

#include <utils/algorithm.h>
#include <utils/layoutbuilder.h>

#include <QStandardItem>

using namespace ProjectExplorer;
using namespace Utils;

namespace CopilotRs::Internal {

static void initEnableAspect(BoolAspect &enableCopilot)
{
    enableCopilot.setSettingsKey(Constants::ENABLE_COPILOT);
    enableCopilot.setDisplayName(Tr::tr("Enable Copilot"));
    enableCopilot.setLabelText(Tr::tr("Enable Copilot"));
    enableCopilot.setToolTip(Tr::tr("Enables the Copilot integration."));
    enableCopilot.setDefaultValue(false);
}

static QList<QStandardItem *> modelItems(const QList<std::pair<QString, QString>> &models,
                                         const QString &current)
{
    const auto item = [](const QString &id, const QString &name) {
        auto result = new QStandardItem(name);
        result->setData(id);
        return result;
    };
    QList<QStandardItem *> items{item({}, Tr::tr("Automatic"))};
    bool hasCurrent = current.isEmpty();
    for (const auto &[id, name] : models) {
        items.append(item(id, name.isEmpty() ? id : name));
        hasCurrent = hasCurrent || id == current;
    }
    // The list may be unavailable, which must not lose the selection.
    if (!hasCurrent)
        items.append(item(current, current));
    return items;
}

CopilotSettings &settings()
{
    static CopilotSettings settings;
    return settings;
}

CopilotSettings::CopilotSettings()
{
    setAutoApply(false);

    autoComplete.setDisplayName(Tr::tr("Auto Request"));
    autoComplete.setSettingsKey("CopilotRs.Autocomplete");
    autoComplete.setLabelText(Tr::tr("Auto request"));
    autoComplete.setDefaultValue(true);
    autoComplete.setToolTip(Tr::tr("Automatically request suggestions for the current text cursor "
                                   "position after changes to the document."));

    displayDelay.setDisplayName(Tr::tr("Display Delay"));
    displayDelay.setSettingsKey("CopilotRs.DisplayDelay");
    displayDelay.setLabelText(Tr::tr("Display delay:"));
    displayDelay.setRange(0, 5000);
    displayDelay.setSuffix(Tr::tr(" ms"));
    displayDelay.setDefaultValue(500);
    displayDelay.setToolTip(Tr::tr("The minimum time between the last keystroke and the "
                                   "appearance of an automatically requested suggestion."));

    nextEditSuggestions.setDisplayName(Tr::tr("Suggest Next Edits"));
    nextEditSuggestions.setSettingsKey("CopilotRs.NextEditSuggestions");
    nextEditSuggestions.setLabelText(Tr::tr("Suggest next edits"));
    nextEditSuggestions.setDefaultValue(true);
    nextEditSuggestions.setToolTip(
        Tr::tr("After you edit a file, preview the change likely to follow, near the cursor "
               "or elsewhere in the file, including rewrites and deletions. Press Tab to go "
               "there and apply it, or Esc to dismiss it. This sends additional requests."));

    proxy.setDisplayName(Tr::tr("Proxy"));
    proxy.setDisplayStyle(StringAspect::DisplayStyle::LineEditDisplay);
    proxy.setSettingsKey("CopilotRs.Proxy");
    proxy.setLabelText(Tr::tr("Proxy:"));
    proxy.setDefaultValue("");
    proxy.setPlaceHolderText("http://localhost:3128");
    proxy.setToolTip(Tr::tr("The proxy server to use for connections."));

    proxyRejectUnauthorized.setDisplayName(Tr::tr("Reject Unauthorized"));
    proxyRejectUnauthorized.setSettingsKey("CopilotRs.ProxyRejectUnauthorized");
    proxyRejectUnauthorized.setLabelText(Tr::tr("Reject unauthorized"));
    proxyRejectUnauthorized.setDefaultValue(true);
    proxyRejectUnauthorized.setToolTip(Tr::tr("Reject unauthorized certificates from the proxy "
                                              "server. Turning this off is a security risk."));

    githubEnterpriseUrl.setDisplayName(Tr::tr("GitHub Enterprise URL"));
    githubEnterpriseUrl.setDisplayStyle(StringAspect::DisplayStyle::LineEditDisplay);
    githubEnterpriseUrl.setSettingsKey("CopilotRs.GithubEnterpriseUrl");
    githubEnterpriseUrl.setLabelText(Tr::tr("GitHub Enterprise URL:"));
    githubEnterpriseUrl.setDefaultValue("");
    githubEnterpriseUrl.setToolTip(Tr::tr("The URL of your GitHub Enterprise server."));

    useOpenFilesContext.setDisplayName(Tr::tr("Use Context from Other Open Files"));
    useOpenFilesContext.setSettingsKey("CopilotRs.UseOpenFilesContext");
    useOpenFilesContext.setLabelText(Tr::tr("Use context from other open files"));
    useOpenFilesContext.setDefaultValue(true);
    useOpenFilesContext.setToolTip(
        Tr::tr("Send parts of other open files, of recent edits made to them, and of the "
               "corresponding header or source file along with requests to improve suggestions."));

    model.setDisplayName(Tr::tr("Model"));
    model.setSettingsKey("CopilotRs.Model");
    model.setLabelText(Tr::tr("Model:"));
    model.setDefaultValue("");
    model.setToolTip(Tr::tr("The model producing the suggestions."));
    model.setFillCallback([this](const StringSelectionAspect::ResultCallback &callback) {
        callback(modelItems({}, model.volatileValue()));
        CopilotClient *client = sharedCopilotClient();
        if (client && client->reachable()) {
            client->requestListModels([this, callback](const auto &models) {
                callback(modelItems(models, model.volatileValue()));
            });
        }
    });

    initEnableAspect(enableCopilot);

    readSettings();

    // TODO: As a workaround we set the enabler after reading the settings, as that does not signal
    // a change.
    autoComplete.setEnabler(&enableCopilot);
    displayDelay.setEnabler(&autoComplete);
    nextEditSuggestions.setEnabler(&enableCopilot);
    useOpenFilesContext.setEnabler(&enableCopilot);
    model.setEnabler(&enableCopilot);
    githubEnterpriseUrl.setEnabler(&enableCopilot);

    proxy.setEnabler(&enableCopilot);
    proxyRejectUnauthorized.setEnabler(&enableCopilot);

    setLayouter([this] {
        using namespace Layouting;

        // Does nothing the first time, as the list is filled on creation then.
        model.refill();

        // clang-format off

        Label warningLabel {
            wordWrap(true),
            textInteractionFlags(
                Qt::LinksAccessibleByMouse | Qt::LinksAccessibleByKeyboard | Qt::TextSelectableByMouse),
            text(Tr::tr("Enabling %1 is subject to your agreement and abidance with your applicable "
                 "%1 terms. It is your responsibility to know and accept the requirements and "
                 "parameters of using tools like %1. This may include, but is not limited to, "
                 "ensuring you have the rights to allow %1 access to your code, as well as "
                 "understanding any implications of your use of %1 and suggestions produced "
                 "(like copyright, accuracy, etc.).")
                       .arg("Copilot")),
        };

        return Column {
            Group {
                title(Tr::tr("Note")),
                Column {
                    warningLabel, br,
                }
            },
            Form {
                new AuthWidget, br,
                enableCopilot, br,
                autoComplete, br,
                displayDelay, br,
                nextEditSuggestions, br,
                useOpenFilesContext, br,
                model, br,
                githubEnterpriseUrl, br,
                hr, br,
                proxy, br,
                proxyRejectUnauthorized, br,
            },
            st
        };
        // clang-format on
    });
}

// Global settings page

class CopilotSettingsPage final : public Core::IOptionsPage
{
public:
    CopilotSettingsPage()
    {
        setId(Constants::COPILOT_GENERAL_OPTIONS_ID);
        setDisplayName("Copilot (Rust)");
        setCategory(Core::Constants::SETTINGS_CATEGORY_AI);
        setSettingsProvider([] { return &settings(); });
    }
};

// Project settings

class CopilotProjectSettings final : public AspectContainer
{
public:
    explicit CopilotProjectSettings(Project *project)
    {
        setAutoApply(true);

        useGlobalSettings.setSettingsKey(Constants::COPILOT_USE_GLOBAL_SETTINGS);

        initEnableAspect(enableCopilot);

        Store map = storeFromVariant(project->namedSettings(Constants::COPILOT_PROJECT_SETTINGS_ID));
        fromMap(map);

        enableCopilot.setEnabled(!useGlobalSettings());
        enableCopilot.addOnChanged(this, [this, project] { save(project); });

        useGlobalSettings.addOnChanged(this, [this, project] {
            enableCopilot.setEnabled(!useGlobalSettings());
            save(project);
        });
    }

    void save(Project *project)
    {
        Store map;
        toMap(map);
        project->setNamedSettings(Constants::COPILOT_PROJECT_SETTINGS_ID, variantFromStore(map));

        // This triggers a restart of the Copilot agent.
        settings().apply();
    }

    static Utils::Key extraDataKey() { return "CopilotRsProjectSettings"; }

    BoolAspect enableCopilot{this};
    UseGlobalAspect useGlobalSettings{Constants::COPILOT_GENERAL_OPTIONS_ID, this};
};

static CopilotProjectSettings *copilotProjectSettings(Project *project)
{
    return projectSettings<CopilotProjectSettings>(project);
}

class CopilotProjectWidget final : public QWidget
{
public:
    CopilotProjectWidget(Project *project)
    {
        CopilotProjectSettings * const ps = copilotProjectSettings(project);
        // clang-format off
        using namespace Layouting;
        Column {
            ps->useGlobalSettings,
            ps->enableCopilot,
            st,
        }.attachTo(this);
        // clang-format on
    }
};

class CopilotProjectPanelFactory final : public ProjectPanelFactory
{
public:
    CopilotProjectPanelFactory()
    {
        setPriority(1000);
        setDisplayName(Tr::tr("Copilot (Rust)"));
        setCreateWidgetFunction([](Project *project) {
            return new CopilotProjectWidget(project);
        });
    }
};

bool isCopilotEnabled(Project *project)
{
    if (!project)
        return settings().enableCopilot();

    CopilotProjectSettings * const ps = copilotProjectSettings(project);
    if (ps->useGlobalSettings())
        return settings().enableCopilot();

    return ps->enableCopilot();
}

bool isCopilotEnabledByProject()
{
    return Utils::anyOf(ProjectManager::projects(), [](Project *project) {
        CopilotProjectSettings * const ps = copilotProjectSettings(project);
        return !ps->useGlobalSettings() && ps->enableCopilot();
    });
}

void setupCopilotSettings()
{
    static CopilotSettingsPage theCopilotSettingsPage;
    static CopilotProjectPanelFactory theCopilotProjectPanelFactory;
}

} // namespace CopilotRs::Internal
