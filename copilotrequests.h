// Copyright (C) 2023 The Qt Company Ltd.
// SPDX-License-Identifier: LicenseRef-Qt-Commercial OR GPL-3.0+ OR GPL-3.0 WITH Qt-GPL-exception-1.0

#pragma once

#include <QtCore/qjsonarray.h>
#include <QtCore/qjsonobject.h>
#include <QtCore/qlist.h>
#include <QtCore/qstring.h>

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
    using namespace Qt::StringLiterals;
    return {{u"line"_s, pos.line}, {u"character"_s, pos.character}};
}

inline TextPos textPosFromJson(const QJsonObject &obj)
{
    using namespace Qt::StringLiterals;
    return {obj.value(u"line"_s).toInt(), obj.value(u"character"_s).toInt()};
}

inline TextRange textRangeFromJson(const QJsonObject &obj)
{
    using namespace Qt::StringLiterals;
    return {
        textPosFromJson(obj.value(u"start"_s).toObject()),
        textPosFromJson(obj.value(u"end"_s).toObject())};
}

inline Status statusFromJson(const QJsonObject &obj)
{
    using namespace Qt::StringLiterals;
    return {obj.value(u"status"_s).toString(), obj.value(u"user"_s).toString()};
}

inline SignInInitiateResult signInInitiateFromJson(const QJsonObject &obj)
{
    using namespace Qt::StringLiterals;
    return {obj.value(u"verificationUri"_s).toString(), obj.value(u"userCode"_s).toString()};
}

inline Completions completionsFromJson(const QJsonObject &obj)
{
    using namespace Qt::StringLiterals;
    Completions result;
    for (const QJsonValue &value : obj.value(u"completions"_s).toArray()) {
        const QJsonObject item = value.toObject();
        if (!item.contains(u"text"_s) || !item.contains(u"range"_s) || !item.contains(u"position"_s))
            continue;
        Completion completion;
        completion.displayText = item.value(u"displayText"_s).toString();
        completion.text = item.value(u"text"_s).toString();
        completion.uuid = item.value(u"uuid"_s).toString();
        completion.position = textPosFromJson(item.value(u"position"_s).toObject());
        completion.range = textRangeFromJson(item.value(u"range"_s).toObject());
        result.completions.append(completion);
    }
    return result;
}

} // namespace CopilotRs
