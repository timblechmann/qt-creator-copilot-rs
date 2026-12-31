// Copyright (C) 2023 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#pragma once

#include <QJsonArray>
#include <QJsonObject>
#include <QList>
#include <QString>

namespace CopilotRs {

struct TextPos
{
    int line = 0; // 0-based
    int character = 0; // 0-based UTF-16 code unit offset
};

struct TextRange
{
    TextPos start;
    TextPos end;
};

struct Status
{
    QString status;
    QString user;
};

struct SignInInitiateResult
{
    QString verificationUri;
    QString userCode;
};

struct Completion
{
    QString displayText;
    QString text;
    QString uuid;
    TextPos position;
    TextRange range;
};

struct Completions
{
    QList<Completion> completions;
};

inline QJsonObject toJson(const TextPos &pos)
{
    return {{"line", pos.line}, {"character", pos.character}};
}

inline TextPos textPosFromJson(const QJsonObject &obj)
{
    return {obj.value("line").toInt(), obj.value("character").toInt()};
}

inline TextRange textRangeFromJson(const QJsonObject &obj)
{
    return {textPosFromJson(obj.value("start").toObject()),
            textPosFromJson(obj.value("end").toObject())};
}

inline Status statusFromJson(const QJsonObject &obj)
{
    return {obj.value("status").toString(), obj.value("user").toString()};
}

inline SignInInitiateResult signInInitiateFromJson(const QJsonObject &obj)
{
    return {obj.value("verificationUri").toString(), obj.value("userCode").toString()};
}

inline Completions completionsFromJson(const QJsonObject &obj)
{
    Completions result;
    for (const QJsonValue &value : obj.value("completions").toArray()) {
        const QJsonObject item = value.toObject();
        if (!item.contains("text") || !item.contains("range") || !item.contains("position"))
            continue;
        Completion completion;
        completion.displayText = item.value("displayText").toString();
        completion.text = item.value("text").toString();
        completion.uuid = item.value("uuid").toString();
        completion.position = textPosFromJson(item.value("position").toObject());
        completion.range = textRangeFromJson(item.value("range").toObject());
        result.completions.append(completion);
    }
    return result;
}

} // namespace CopilotRs
