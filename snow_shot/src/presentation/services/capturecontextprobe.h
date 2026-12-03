// SPDX-License-Identifier: GPL-3.0-or-later
#ifndef SNOW_SHOT_PRESENTATION_CAPTURECONTEXTPROBE_H
#define SNOW_SHOT_PRESENTATION_CAPTURECONTEXTPROBE_H

#include "snow_shot/storage/applicationstorage.h"

#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QFont>
#include <QImage>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QPainter>
#include <QPointer>
#include <QProcess>
#include <QProcessEnvironment>
#include <QSaveFile>
#include <QTextLayout>
#include <QTextOption>
#include <QTimer>
#include <QtMath>

#include <functional>
#include <iterator>
#include <memory>
#include <utility>
#include <vector>

#ifdef Q_OS_WIN
#include <qt_windows.h>
#endif

namespace snow_shot::presentation {

struct CaptureContext {
    // Drawn under the image when the user asks for it.
    QString text;
    // Embedded in copied PNGs and written beside saved files. Opaque to the application.
    QJsonObject sidecar;

    [[nodiscard]] QByteArray embedded() const {
        return sidecar.isEmpty() ? QByteArray{}
                                 : QJsonDocument(sidecar).toJson(QJsonDocument::Compact);
    }
};

// Runs a user-configured command when a capture starts and annotates the result with its output.
//
// The command is described by capture-context.json next to the configuration file, rather than by
// a setting, so that no settings channel can make the application launch programs:
//   {"command": ["program", "argument"], "processes": ["name.exe"],
//    "timeout_ms": 1500, "failure_text": "..."}
// It runs only while one of the listed processes owns the foreground window, receives
// SNOW_CAPTURE_PID and SNOW_CAPTURE_TITLE, and prints {"text": "...", "sidecar": {...}}.
// Nothing stays running between captures.
class CaptureContextProbe final {
  public:
    using Ready = std::function<void(CaptureContext)>;

    struct Run {
        QPointer<QProcess> process;
        int timeoutMs = 0;
        QString failureText;
        bool done = false;
        CaptureContext result;
        std::vector<Ready> waiting;

        [[nodiscard]] CaptureContext failure() const {
            return {failureText,
                    failureText.isEmpty()
                        ? QJsonObject{}
                        : QJsonObject{{QStringLiteral("error"), failureText}}};
        }

        void finish(CaptureContext value) {
            if (std::exchange(done, true))
                return;
            result = std::move(value);
            for (auto& callback : std::exchange(waiting, {}))
                callback(result);
        }
    };
    using Handle = std::shared_ptr<Run>;

    ~CaptureContextProbe() {
        discard();
    }

    // Call before any capture window takes the foreground.
    void begin() {
        discard();
#ifdef Q_OS_WIN
        const HWND window = GetForegroundWindow();
        DWORD pid = 0;
        if (window == nullptr || GetWindowThreadProcessId(window, &pid) == 0 || pid == 0) {
            return;
        }
        const QJsonObject config = readConfig();
        const QStringList command = strings(config.value(QStringLiteral("command")));
        if (command.isEmpty() ||
            !strings(config.value(QStringLiteral("processes")))
                 .contains(processName(pid), Qt::CaseInsensitive)) {
            return;
        }
        wchar_t title[512]{};
        const int length = GetWindowTextW(window, title, static_cast<int>(std::size(title)));

        m_run = std::make_shared<Run>();
        m_run->timeoutMs = qBound(0, config.value(QStringLiteral("timeout_ms")).toInt(1500), 10000);
        m_run->failureText = config.value(QStringLiteral("failure_text")).toString();
        auto environment = QProcessEnvironment::systemEnvironment();
        environment.insert(QStringLiteral("SNOW_CAPTURE_PID"), QString::number(pid));
        environment.insert(QStringLiteral("SNOW_CAPTURE_TITLE"),
                           QString::fromWCharArray(title, length));
        auto* process = new QProcess;
        m_run->process = process;
        process->setProcessEnvironment(environment);
        process->setStandardErrorFile(QProcess::nullDevice());
        const std::weak_ptr<Run> weak = m_run;
        QObject::connect(process, &QProcess::finished, process, [weak, process](int, QProcess::ExitStatus) {
            if (const auto run = weak.lock())
                run->finish(parse(process->readAllStandardOutput()));
            process->deleteLater();
        });
        QObject::connect(process, &QProcess::errorOccurred, process,
                         [weak, process](QProcess::ProcessError error) {
                             if (error != QProcess::FailedToStart)
                                 return;
                             if (const auto run = weak.lock())
                                 run->finish(run->failure());
                             process->deleteLater();
                         });
        process->start(command.first(), command.mid(1));
#endif
    }

    void discard() {
        // An export may still be waiting for the run; otherwise nobody needs its result.
        if (m_run && m_run.use_count() == 1 && m_run->process && !m_run->done)
            m_run->process->kill();
        m_run.reset();
    }

    // The run of the current capture. Exports hold it, so a later capture cannot replace it.
    [[nodiscard]] Handle current() const {
        return m_run;
    }

    // Calls back at once unless the command is still running, and then at the latest after the
    // configured timeout. The callback does not outlive the context object.
    static void request(const Handle& run, QObject* context, Ready ready) {
        if (!run || run->done) {
            ready(run ? run->result : CaptureContext{});
            return;
        }
        const auto pending = std::make_shared<Ready>(std::move(ready));
        const QPointer<QObject> guard(context);
        const auto deliver = [pending, guard](CaptureContext value) {
            auto callback = std::exchange(*pending, {});
            if (callback && guard)
                callback(std::move(value));
        };
        run->waiting.push_back(deliver);
        QTimer::singleShot(run->timeoutMs, context, [run, deliver] {
            deliver(run->done ? run->result : run->failure());
        });
    }

    static QImage annotated(const QImage& image, const QString& text) {
        if (image.isNull() || text.isEmpty())
            return image;
        const qreal scale = image.devicePixelRatio();
        QImage source = image;
        source.setDevicePixelRatio(1.0);
        // Physical pixels throughout; a capture of a scaled display gets proportionate text.
        const int pixel = qBound(13, source.width() / 110, 26);
        QFont font(QStringLiteral("Consolas"));
        font.setPixelSize(pixel);
        font.setStyleHint(QFont::Monospace);
        const int padding = pixel * 2 / 3;
        const int width = qMax(source.width(), pixel * 28);

        std::vector<std::unique_ptr<QTextLayout>> layouts;
        qreal height = padding;
        for (const QString& paragraph : text.split(QLatin1Char('\n'))) {
            auto layout = std::make_unique<QTextLayout>(paragraph, font);
            QTextOption option;
            option.setWrapMode(QTextOption::WrapAtWordBoundaryOrAnywhere);
            layout->setTextOption(option);
            layout->beginLayout();
            for (QTextLine line = layout->createLine(); line.isValid();
                 line = layout->createLine()) {
                line.setLineWidth(width - 2 * padding);
                line.setPosition(QPointF(padding, height));
                height += line.height();
            }
            layout->endLayout();
            layouts.push_back(std::move(layout));
        }
        height += padding;

        QImage result(width, source.height() + qCeil(height),
                      QImage::Format_ARGB32_Premultiplied);
        if (result.isNull())
            return image;
        const QColor band(24, 26, 30);
        result.fill(band);
        result.setColorSpace(source.colorSpace());
        QPainter painter(&result);
        painter.setCompositionMode(QPainter::CompositionMode_Source);
        painter.drawImage(0, 0, source);
        painter.setCompositionMode(QPainter::CompositionMode_SourceOver);
        painter.setRenderHint(QPainter::TextAntialiasing);
        painter.setPen(QColor(222, 226, 232));
        for (const auto& layout : layouts)
            layout->draw(&painter, QPointF(0, source.height()));
        painter.end();
        result.setDevicePixelRatio(scale);
        return result;
    }

    static void writeSidecar(const QString& imagePath, const QJsonObject& sidecar) {
        if (sidecar.isEmpty() || sidecar.contains(QStringLiteral("error")))
            return;
        const QFileInfo info(imagePath);
        QSaveFile file(info.path() + QLatin1Char('/') + info.completeBaseName() +
                       QStringLiteral(".cam.json"));
        if (file.open(QIODevice::WriteOnly)) {
            file.write(QJsonDocument(sidecar).toJson());
            static_cast<void>(file.commit());
        }
    }

  private:
    static QStringList strings(const QJsonValue& value) {
        QStringList result;
        for (const QJsonValue& item : value.toArray())
            result.append(item.toString());
        return result;
    }

    static QJsonObject readConfig() {
        const auto& applicationStorage = storage::ApplicationStorage::instance();
        if (!applicationStorage.isInitialized())
            return {};
        QFile file(QDir(applicationStorage.configurationDirectory())
                       .filePath(QStringLiteral("capture-context.json")));
        if (!file.open(QIODevice::ReadOnly))
            return {};
        return QJsonDocument::fromJson(file.read(64 * 1024)).object();
    }

    static CaptureContext parse(const QByteArray& output) {
        const QJsonObject object = QJsonDocument::fromJson(output.trimmed()).object();
        return {object.value(QStringLiteral("text")).toString().left(4000),
                object.value(QStringLiteral("sidecar")).toObject()};
    }

#ifdef Q_OS_WIN
    static QString processName(DWORD pid) {
        const HANDLE handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
        if (handle == nullptr)
            return {};
        wchar_t path[1024]{};
        DWORD size = static_cast<DWORD>(std::size(path));
        const bool ok = QueryFullProcessImageNameW(handle, 0, path, &size) != FALSE;
        CloseHandle(handle);
        return ok ? QFileInfo(QString::fromWCharArray(path, static_cast<int>(size))).fileName()
                  : QString{};
    }
#endif

    std::shared_ptr<Run> m_run;
};

} // namespace snow_shot::presentation

#endif // SNOW_SHOT_PRESENTATION_CAPTURECONTEXTPROBE_H
