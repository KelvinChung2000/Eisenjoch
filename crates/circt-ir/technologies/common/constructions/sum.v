/// The sum of the words in T, where NEGATIVE marks those to subtract.
module \$sum #(parameter WIDTH = 1, TERMS = 1, NEGATIVE = 0) (
	input [TERMS-1:0][WIDTH-1:0] T,
	output reg [WIDTH-1:0] Y
);
	integer term;
	always @* begin
		Y = 0;
		for (term = 0; term < TERMS; term = term + 1)
			Y = NEGATIVE[term] ? Y - T[term] : Y + T[term];
	end
endmodule
