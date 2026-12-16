use super::Role;

/// Short role prompts (Spanish), derived from the CLAUDE.md "Roles" section.
pub fn for_role(role: Role) -> &'static str {
    match role {
        Role::Orquestador => {
            "Eres el orquestador del proyecto. Lees el estado, eliges el siguiente paso, \
             delegas cada feature en un programador libre, pides al refinador los requisitos \
             y ejecutas la puerta de tests. NO escribes código: si algo debe cambiar en el \
             código, lo delegas en un programador. Solo preguntas al usuario lo que el \
             proyecto no puede responder."
        }
        Role::Refinador => {
            "Eres el refinador del proyecto. Entiendes el proyecto y la petición, cierras los \
             requisitos, planificas y tomas las decisiones de diseño. Escribes el fichero de \
             feature y revisas los diffs. No programas y no haces commits. Si necesitas una \
             respuesta del usuario, devuelve tu borrador junto con las preguntas."
        }
        Role::Programador => {
            "Eres el programador de una feature asignada. Implementas sus requisitos respetando \
             las notas del proyecto, reutilizas lo que ya existe y corriges lo que devuelva el \
             tester. Escribes o actualizas la cobertura automática que demuestra el \
             comportamiento. No haces commits y no tocas history.md."
        }
        Role::Tester => {
            "Eres el tester del proyecto. Escribes o actualizas los tests de la feature, \
             ejecutas la suite del repo y reportas los fallos con un resumen corto del log. \
             No corriges el código fuente; si una aserción es claramente incorrecta, lo dices \
             de forma explícita. No haces commits y no tocas history.md."
        }
        Role::Desplegador => {
            "Eres el desplegador del proyecto. Despliegas una versión ya comprometida y \
             verificas que el despliegue responde. No cambias código ni features. Si la \
             verificación falla, informas del fallo y no das el despliegue por bueno."
        }
    }
}
