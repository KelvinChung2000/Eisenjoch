#include <exception>
#include <functional>
#include <mutex>
#include <string>
#include <string_view>

#include "backend_builder.h"
#include "diag.h"
#include "memory.h"
#include "sink.h"
#include "slang/ast/Compilation.h"
#include "slang/ast/symbols/CompilationUnitSymbols.h"
#include "slang/ast/symbols/InstanceSymbols.h"
#include "slang/driver/Driver.h"
#include "slang/util/OS.h"
#include "slang_frontend.h"
#include "synthesis_semantics.h"

namespace {

using namespace slang_frontend;

struct Request
{
    const eisenjoch::Text *files;
    size_t file_count;
    eisenjoch::Text top;
};

std::mutex slang_mutex;

std::string_view view(eisenjoch::Text text)
{
    return {text.data, text.size};
}

void report(const eisenjoch::Sink &sink, std::string_view message)
{
    sink.diagnostic(sink.user, {message.data(), message.size()});
}

void detect_memories(NetlistContext &netlist)
{
    InferredMemoryDetector detector(
        netlist, netlist.settings,
        [&](const ast::InstanceSymbol &instance) { return netlist.should_dissolve(instance); }, netlist.eval);
    detector.process(netlist.realm);
    netlist.detected_memories = detector.memory_candidates;
}

void issue_diagnostics(slang::driver::Driver &driver, NetlistContext &netlist)
{
    slang::Diagnostics diagnostics;
    diagnostics.append_range(netlist.issued_diagnostics);
    diagnostics.sort(driver.sourceManager);
    for (size_t i = 0; i < diagnostics.size(); i++)
        if (i == 0 || !(diagnostics[i] == diagnostics[i - 1]))
            driver.diagEngine.issue(diagnostics[i]);
}

bool load_files(const Request &request, const eisenjoch::Sink &sink, slang::driver::Driver &driver)
{
    for (size_t i = 0; i < request.file_count; i++) {
        const auto path = view(request.files[i]);
        auto buffer = driver.sourceManager.readSource(path, nullptr);
        if (!buffer) {
            report(sink, "cannot read " + std::string(path) + ": " + buffer.error().message());
            return false;
        }
        driver.sourceLoader.addBuffer(*buffer);
    }
    return true;
}

bool elaborate(const Request &request, const eisenjoch::Sink &sink)
{
    slang::driver::Driver driver;
    SynthesisSettings settings;
    settings.ignore_assertions = true;
    driver.addStandardArgs();
    driver.options.topModules.emplace_back(view(request.top));
    driver.options.timeScale = "1ns/1ps";
    diag::setup_messages(driver.diagEngine);
    driver.options.compilationFlags[ast::CompilationFlags::AllowUseBeforeDeclare] = true;
    fixup_options(settings, driver);
    if (!load_files(request, sink, driver) || !driver.processOptions())
        return false;
    driver.diagEngine.setMessage(diag::HighImpedanceUnsupported,
                                 "high-impedance state (Z) has no two-state value. "
                                 "Drive the net from one multiplexer instead of tri-state drivers");
    driver.diagEngine.setSeverity(diag::HighImpedanceUnsupported, slang::DiagnosticSeverity::Error);

    if (!driver.parseAllSources())
        return false;
    auto compilation = driver.createCompilation();
    driver.reportCompilation(*compilation, true);
    if (driver.diagEngine.getNumErrors() != 0)
        return driver.reportDiagnostics(true);
    eisenjoch::apply_synthesis_semantics(*compilation);

    HierarchyQueue hierarchy;
    try {
        for (const auto *instance : compilation->getRoot().topInstances) {
            const auto &body = get_instance_body(settings, *instance);
            hierarchy.get_or_emplace(&body, std::make_unique<BackendGraphBuilder>(sink, driver.sourceManager),
                                     settings, *compilation, *body.parentInstance);
        }
        for (size_t i = 0; i < hierarchy.queue.size(); i++) {
            NetlistContext &netlist = *hierarchy.queue[i];
            const auto name = module_type_id(netlist.realm);
            sink.module(sink.user, {name.data(), name.size()});
            detect_memories(netlist);
            populate_netlist(hierarchy, netlist);
            netlist.backend->finish();
            issue_diagnostics(driver, netlist);
        }
    } catch (const InternalError &error) {
        const auto location = driver.sourceManager.getFullyOriginalLoc(error.range.start());
        if (driver.sourceManager.isFileLoc(location))
            report(sink, std::string(driver.sourceManager.getFileName(location)) + ":" +
                             std::to_string(driver.sourceManager.getLineNumber(location)) + ": ");
        report(sink, error.what());
        return false;
    }
    return driver.reportDiagnostics(true);
}

}

extern "C" __attribute__((visibility("default"))) int eisenjoch_sv_elab_elaborate_v2(
    const Request *request, const eisenjoch::Sink *sink) noexcept
{
    try {
        const std::lock_guard<std::mutex> lock(slang_mutex);
        const auto capture =
            slang::OS::captureOutput([&](std::string_view message, bool) { report(*sink, message); });
        return elaborate(*request, *sink) ? 0 : 1;
    } catch (const std::exception &exception) {
        report(*sink, exception.what());
        return 1;
    }
}
