#include "synthesis_semantics.h"

#include <algorithm>
#include <string_view>

#include "slang/ast/ASTVisitor.h"
#include "slang/syntax/AllSyntax.h"

namespace eisenjoch {

namespace {

using namespace slang;

bool is_full_case_comment(const parsing::Trivia &trivia)
{
    if (trivia.kind != parsing::TriviaKind::LineComment && trivia.kind != parsing::TriviaKind::BlockComment)
        return false;
    auto text = trivia.getRawText();
    text.remove_prefix(2);
    text.remove_prefix(std::min(text.find_first_not_of(" \t"), text.size()));
    const bool is_directive = text.starts_with("synopsys ") || text.starts_with("synthesis ");
    return is_directive && text.find("full_case") != std::string_view::npos;
}

bool has_full_case_comment(const ast::CaseStatement &statement)
{
    if (!statement.syntax || statement.syntax->kind != syntax::SyntaxKind::CaseStatement)
        return false;
    const auto &items = statement.syntax->as<syntax::CaseStatementSyntax>().items;
    return !items.empty() && std::ranges::any_of(items[0]->getFirstToken().trivia(), is_full_case_comment);
}

bool is_static(parsing::Token token)
{
    return token.kind == parsing::TokenKind::StaticKeyword;
}

bool is_declared_static(const ast::SubroutineSymbol &subroutine)
{
    const auto *syntax = subroutine.getSyntax();
    const auto *declaration = syntax ? syntax->as_if<syntax::FunctionDeclarationSyntax>() : nullptr;
    return declaration && is_static(declaration->prototype->lifetime);
}

bool is_declared_static(const ast::VariableSymbol &variable)
{
    const auto *syntax = variable.getSyntax();
    const auto *declaration =
        syntax && syntax->parent ? syntax->parent->as_if<syntax::DataDeclarationSyntax>() : nullptr;
    return declaration && std::ranges::any_of(declaration->modifiers, is_static);
}

struct SynthesisSemantics : ast::ASTVisitor<SynthesisSemantics, ast::VisitFlags::Statements>
{
    const ast::Compilation &compilation;

    explicit SynthesisSemantics(const ast::Compilation &compilation) : compilation(compilation) {}

    void handle(const ast::CaseStatement &statement)
    {
        const bool has_attribute =
            std::ranges::any_of(compilation.getAttributes(statement), [](const ast::AttributeSymbol *attribute) {
                return attribute->name == "full_case" && attribute->getValue().isTrue();
            });
        if (statement.check == ast::UniquePriorityCheck::None && (has_attribute || has_full_case_comment(statement)))
            const_cast<ast::CaseStatement &>(statement).check = ast::UniquePriorityCheck::Priority;
        visitDefault(statement);
    }

    void handle(const ast::SubroutineSymbol &subroutine)
    {
        if (!is_declared_static(subroutine))
            subroutine.visit(ast::makeVisitor([](auto &, const ast::VariableSymbol &variable) {
                if (!is_declared_static(variable))
                    const_cast<ast::VariableSymbol &>(variable).lifetime = ast::VariableLifetime::Automatic;
            }));
        visitDefault(subroutine);
    }
};

}

void apply_synthesis_semantics(const ast::Compilation &compilation)
{
    compilation.getRootNoFinalize().visit(SynthesisSemantics(compilation));
}

}
