# MengerVibes 0.4.0

- Proyectos y grafos matemáticos: la escena se puede construir y editar con nodos matemáticos, incluidos los fractales, en espacios de trabajo con vistas de nodos y paneles de evaluación. Un proyecto guarda el grafo y sus presets; Proyecto > Nuevo parte de la escena inicial y «Añadir espacio de trabajo» copia el actual.
- Presets dentro del proyecto, cada uno con su miniatura recortada al encuadre. Cada preset se exporta a un fichero `.mvpreset` y se importa en otro proyecto, y los presets antiguos (carpeta `presets/` o ficheros de texto) se importan una vez. Se retira el botón Reset to Defaults.
- Renderizado por CPU: el visor puede usar la CPU, con las fórmulas fractales compiladas a un camino nativo y una resolución que se ajusta sola al tiempo de cada fotograma. Al moverte no se calculan sombras proyectadas ni oclusión ambiental, y al parar la imagen se refina por bloques.
- Navegación con la GPU sin ruido: al girar, el sombreado es el mismo que en la CPU, sin granulado de una sola muestra.
- CPU y GPU comparten el material Principled (especular GGX, capa transparente, metal y emisión) y el cono del sol, con muestreo múltiple por importancia en Path Traced. Desaparecen las luciérnagas de la capa transparente en la GPU.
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
