// Copyright (C) 2023 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#include "authwidget.h"

#include "copilotclient.h"
#include "copilotsettings.h"
#include "copilottr.h"

#include <utils/guardedcallback.h>
#include <utils/layoutbuilder.h>
#include <utils/qtcassert.h>
#include <utils/stringutils.h>

#include <QtWidgets/qmessagebox.h>

#include <QtGui/qdesktopservices.h>

using namespace CopilotRs::Internal;
using namespace Utils;
using namespace Qt::StringLiterals;

namespace CopilotRs {

AuthWidget::AuthWidget(QWidget *parent)
    : QWidget(parent)
{
    using namespace Layouting;

    m_button = new QPushButton(Tr::tr("Sign In"));
    m_button->setEnabled(false);
    m_progressIndicator = new ProgressIndicator(ProgressIndicatorSize::Small);
    m_progressIndicator->setVisible(false);
    m_statusLabel = new QLabel();
    m_statusLabel->setVisible(false);
    m_statusLabel->setTextInteractionFlags(Qt::TextInteractionFlag::TextSelectableByMouse
                                           | Qt::TextInteractionFlag::TextSelectableByKeyboard);

    // clang-format off
    Column {
        Row {
            m_button, m_progressIndicator, st
        },
        m_statusLabel
    }.attachTo(this);
    // clang-format on

    connect(m_button, &QPushButton::clicked, this, [this]() {
        if (m_status == Status::SignedIn)
            signOut();
        else if (m_status == Status::SignedOut)
            signIn();
        else
            updateClient();
    });

    connect(&settings(), &CopilotSettings::applied, this, [this] { updateClient(); });
    connect(&settings().enableCopilot, &BoolAspect::volatileValueChanged, this, [this] {
        updateClient();
    });

    updateClient();
}

AuthWidget::~AuthWidget() = default;

void AuthWidget::setState(const QString &buttonText, const QString &errorText, bool working)
{
    m_button->setText(buttonText);
    m_button->setVisible(true);
    m_progressIndicator->setVisible(working);
    m_statusLabel->setText(errorText);
    m_statusLabel->setVisible(!m_statusLabel->text().isEmpty());
    m_button->setEnabled(!working);
}

void AuthWidget::setClient(Internal::CopilotClient *client)
{
    if (m_client == client)
        return;
    if (m_client)
        disconnect(m_client, &CopilotClient::initialized, this, &AuthWidget::checkStatus);
    m_client = client;
    if (m_client) {
        connect(m_client, &CopilotClient::initialized, this, &AuthWidget::checkStatus,
                Qt::UniqueConnection);
        connect(m_client, &QObject::destroyed, this, [this, client] {
            if (client == m_client) {
                m_client = nullptr;
                m_progressIndicator->hide();
                m_button->setEnabled(false);
            }
        });
        if (m_client->reachable())
            checkStatus();
        else
            setState(Tr::tr("Sign In"), {}, true);
    }
}

void AuthWidget::updateClient()
{
    setClient(sharedCopilotClient());
    const bool enabled = settings().enableCopilot.volatileValue() || isCopilotEnabledByProject();
    if (!enabled || !m_client) {
        setState(Tr::tr("Sign In"), {}, false);
        m_button->setEnabled(false);
        return;
    }
    if (!m_client->reachable())
        setState(Tr::tr("Sign In"), {}, true);
}

void AuthWidget::checkStatus()
{
    if (!isEnabled())
        return;
    if (!m_client) {
        updateClient();
        if (!m_client)
            return;
    }

    QTC_ASSERT(m_client->reachable(), return);

    setState(Tr::tr("Checking status..."), {}, true);

    m_client->requestCheckStatus(
        false, guardedCallback(this, [this](const Utils::Result<CopilotRs::Status> &result) {
            if (!result) {
                setState(Tr::tr("Failed to authenticate"), result.error(), false);
                return;
            }

            if (result->user.isEmpty()) {
                setState(Tr::tr("Sign In"), {}, false);
                m_status = Status::SignedOut;
                return;
            }

            setState(Tr::tr("Sign Out %1").arg(result->user), {}, false);
            m_status = Status::SignedIn;
        }));
}

void AuthWidget::signIn()
{
    if (!m_client) {
        updateClient();
        if (!m_client)
            return;
    }
    QTC_ASSERT(m_client->reachable(), return);

    setState(Tr::tr("Signing in..."), {}, true);

    m_client->requestSignInInitiate(guardedCallback(
        this, [this](const Utils::Result<CopilotRs::SignInInitiateResult> &result) {
            if (!result) {
                const QString error = Tr::tr("The sign-in request failed: %1").arg(result.error());
                setState(Tr::tr("Sign In"), error, false);
                return;
            }

            Utils::setClipboardAndSelection(result->userCode);

            QDesktopServices::openUrl(QUrl(result->verificationUri));

            m_statusLabel->setText(Tr::tr("A browser window will open. Enter the code %1 when "
                                          "asked.\nThe code has been copied to your clipboard.")
                                       .arg(result->userCode));
            m_statusLabel->setVisible(true);

            m_client->requestSignInConfirm(
                result->userCode,
                guardedCallback(this, [this](const Utils::Result<CopilotRs::Status> &result) {
                    if (!result) {
                        QMessageBox::critical(this,
                                              Tr::tr("Login Failed"),
                                              Tr::tr("The login request failed: %1")
                                                  .arg(result.error()));
                        setState(Tr::tr("Sign In"), result.error(), false);
                        return;
                    }

                    setState(Tr::tr("Sign Out %1").arg(result->user), {}, false);
                    m_status = Status::SignedIn;
                }));
        }));
}

void AuthWidget::signOut()
{
    if (!m_client) {
        updateClient();
        if (!m_client)
            return;
    }
    QTC_ASSERT(m_client->reachable(), return);

    setState(Tr::tr("Signing out..."), {}, true);

    m_client->requestSignOut(
        guardedCallback(this, [this](const Utils::Result<CopilotRs::Status> &result) {
            QTC_ASSERT(result, return);
            QTC_ASSERT(result->status == u"NotSignedIn"_s, return);

            checkStatus();
        }));
}

} // namespace CopilotRs
