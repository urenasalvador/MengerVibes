# MengerVibes · próxima versión

- Se retira Noise Threshold del visor y del render PNG, en GPU y CPU: apenas ahorraba tiempo y oscurecía las sombras profundas.
- Oclusión ambiental trazada con rayos en GPU y CPU: cuatro rayos por muestra que convergen al refinar, sin las bandas de la versión anterior en fractales complejos. La intensidad es la misma al moverte que en reposo, y por encima de 1 sigue oscureciendo.
- Saturación de la luz del entorno (Environment Lighting): de 0, luz gris, a 1, colores originales. El fondo visible conserva su color.
- El estilo Studio y los entornos procedurales funcionan también en la CPU.
- Al subir las muestras del visor, el refinado continúa en lugar de empezar de nuevo, en GPU y CPU.
- La barra de progreso muestra los pases (Pass n/total) en GPU y CPU, también al terminar.
- El refinado en reposo de la GPU envía hasta ocho bloques por fotograma de la interfaz: refina bastante más rápido.
- En la CPU, el presupuesto de tiempo de navegación (Pass budget) es ajustable y compartido con la GPU.
- Al girar la rueda sobre el visor, la velocidad de navegación aparece un momento abajo a la izquierda.
- Render PNG: nombre del fichero con la fecha y hora del equipo y el tiempo de render (nombre_aammdd_hhmm_tiempo), con un campo para el nombre. Durante el render la interfaz se oscurece y solo responden Cancelar render y cerrar el programa.
- Cerrar el programa con cambios sin guardar o con un render en marcha abre un diálogo propio: Guardar y cerrar, Cerrar sin guardar o Cancelar, que deja seguir el render.
- «Join with sibling» conserva el área desde la que se lanza; si la vecina está dividida en varias áreas, la opción se desactiva.
- La rueda sobre deslizadores y campos ya no desplaza el panel, ni cambia el valor sobre el texto de la etiqueta. Las etiquetas no se pueden seleccionar.
- El panel Navigation ya no tiene Camera roll ni Reset rotation; el giro se edita en el nodo Camera.

# MengerVibes 0.4.0

- Proyectos y grafos matemáticos: la escena se puede construir y editar con nodos matemáticos, incluidos los fractales, en espacios de trabajo con vistas de nodos y paneles de evaluación. Un proyecto guarda el grafo y sus presets; Proyecto > Nuevo parte de la escena inicial y «Añadir espacio de trabajo» copia el actual.
- Presets dentro del proyecto, cada uno con su miniatura recortada al encuadre. Cada preset se exporta a un fichero `.mvpreset` y se importa en otro proyecto, y los presets antiguos (carpeta `presets/` o ficheros de texto) se importan una vez. Se retira el botón Reset to Defaults.
- Renderizado por CPU: el visor puede usar la CPU, con las fórmulas fractales compiladas a un camino nativo y una resolución que se ajusta sola al tiempo de cada fotograma. Al moverte no se calculan sombras proyectadas ni oclusión ambiental, y al parar la imagen se refina por bloques.
- Navegación con la GPU sin ruido: al girar, el sombreado es el mismo que en la CPU, sin granulado de una sola muestra.
- CPU y GPU comparten el material Principled (especular GGX, capa transparente, metal y emisión) y el cono del sol, con muestreo múltiple por importancia en Path Traced. Desaparecen los fireflies de la capa transparente en la GPU.
- Oclusión ambiental más estable: la intensidad se ve igual al moverte que al refinar, el radio escala con la distancia a la superficie y las superficies cóncavas suaves oscurecen como deben.
- La luz ambiental de un HDRI sale de un mapa de irradiancia pequeño, más limpio. Más margen en los controles: apertura hasta f/512, y rangos ampliados de la intensidad de la oclusión y del sol.
- El refinado en reposo envía hasta dos bloques por fotograma de la interfaz, y la GPU termina cada muestra antes.
- La interfaz usa la fuente Roboto (SIL OFL 1.1).
- Licencias: el ZIP incluye ahora `THIRD_PARTY_NOTICES.md` con los avisos y textos de licencia de todas las dependencias, y Acerca de enlaza a él y acredita el muestreo de ruido azul y Open Image Denoise.

# MengerVibes 0.3.0

- Navegación con resolución adaptativa y refinamiento por bloques en el visor.
- Muestreo subpíxel R2, Sobol y STBN. Noise Threshold adaptativo y límite de tiempo para exportar PNG.
- Denoise progresivo en el visor con intervalo configurable y diagnóstico del tiempo del still.
- HDRI con muestreo de importancia en Path Traced y en Ambient + AO. Intensidad hasta 10.
- Profundidad de campo con apertura circular o de 3 a 16 palas y rotación del diafragma.
- Sierpinski y Four-Branch Knot. Profundidad máxima configurable de 14 para las ocho fórmulas y sus mutaciones.
- Las pestañas y el menú de presets conservan la acumulación del visor. El panel Render conserva los contornos de las casillas al pasar el ratón.
