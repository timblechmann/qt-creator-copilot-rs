// Copyright (C) 2023 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#pragma once

#include <utils/aspects.h>

namespace ProjectExplorer { class Project; }

namespace CopilotRs::Internal {

class CopilotSettings final : public Utils::AspectContainer
{
public:
    CopilotSettings();

    Utils::BoolAspect autoComplete{this};
    Utils::IntegerAspect displayDelay{this};
    Utils::BoolAspect enableCopilot{this};
    Utils::BoolAspect nextEditSuggestions{this};
    Utils::BoolAspect useOpenFilesContext{this};
    Utils::StringSelectionAspect model{this};

    Utils::StringAspect proxy{this};
    Utils::BoolAspect proxyRejectUnauthorized{this};

    Utils::StringAspect githubEnterpriseUrl{this};
};

CopilotSettings &settings();

bool isCopilotEnabled(ProjectExplorer::Project *project);
bool isCopilotEnabledByProject();

void setupCopilotSettings();

} // namespace CopilotRs::Internal

